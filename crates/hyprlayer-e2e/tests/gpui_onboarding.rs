use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity};
use hyprlayer_client::hosts::{Host, Target};
use hyprlayer_client::setup::{SetupStep, step_done};
use hyprlayer_client::ssh::Ssh;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::setup::SetupStatus;
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::desktop::Setup;
use hyprlayer_desktop::features::onboarding::Onboarding;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap::HelpTour;
use hyprlayer_e2e::desktop::{Shell, painted, relayed_ssh};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::proxy::Proxy;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_ui::input::focus_ring;

const SETTLE: Duration = Duration::from_secs(30);
const AGENTS: Duration = Duration::from_secs(120);

#[cfg(not(windows))]
const PM_NAME: &str = "brew";
#[cfg(not(windows))]
const PM_ID: &str = "homebrew";

#[cfg(windows)]
const PM_NAME: &str = "winget";
#[cfg(windows)]
const PM_ID: &str = "winget";

fn sh_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn absent_path(sandbox: &Sandbox, name: &str) -> PathBuf {
    sandbox
        .root
        .join("absent")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn setup(d: &Value) -> &Value {
    &d["setup"]
}

fn step(d: &Value) -> u64 {
    d["setup"]["step"].as_u64().unwrap_or(0)
}

fn bytes(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn wizard(shell: &Shell) -> Option<Entity<Onboarding>> {
    shell.cx.read(|cx| match &shell.desktop.read(cx).setup {
        Setup::Shown(w, _) => Some(w.clone()),
        Setup::Opening { .. } | Setup::Hidden => None,
    })
}

fn set_override_in_settings(sandbox: &Sandbox, key: &str, path: &Path) {
    let file = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&file);
    settings["binaryOverrides"][key] = json!(path);
    std::fs::write(
        &file,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("write settings");
}

fn remove_override_in_settings(sandbox: &Sandbox, key: &str) {
    let file = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&file);
    if let Some(map) = settings["binaryOverrides"].as_object_mut() {
        map.remove(key);
    }
    std::fs::write(
        &file,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("write settings");
}

fn write_ready_thoughts_config(sandbox: &Sandbox) -> PathBuf {
    let thoughts_dir = sandbox.home.join("thoughts");
    std::fs::create_dir_all(&thoughts_dir).expect("create thoughts dir");
    let mut cli_cfg = sandbox.read_json(&sandbox.cli_config());
    cli_cfg["thoughts"] = json!({
        "user": "e2e",
        "backend": {
            "kind": "git",
            "thoughtsRepo": thoughts_dir,
            "reposDir": "repos",
            "globalDir": "global"
        },
        "repoMappings": {}
    });
    std::fs::write(
        sandbox.cli_config(),
        serde_json::to_vec_pretty(&cli_cfg).expect("encode cli config"),
    )
    .expect("write cli config");
    thoughts_dir
}

fn set_lead_harness_in_settings(sandbox: &Sandbox, harness: Option<&str>) {
    let file = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&file);
    match harness {
        Some(h) => settings["agentControl"]["lead"]["harness"] = json!(h),
        None => {
            if let Some(obj) = settings["agentControl"]["lead"].as_object_mut() {
                obj.remove("harness");
            }
        }
    }
    std::fs::write(
        &file,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("write settings");
}

#[cfg(unix)]
fn install_isolated_shell(sandbox: &mut Sandbox, path_dirs: &[&Path]) {
    let shell = sandbox.root.join("login-shell").join("sh");
    std::fs::create_dir_all(shell.parent().expect("shell dir")).expect("create shell dir");
    let joined = path_dirs
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = -lic ] && exit 1\nPATH='{joined}:/usr/bin:/bin'\nexport PATH\nexec /bin/sh -c \"$2\"\n"
    );
    hyprlayer_core::process::write_executable(&shell, &script).expect("write isolated shell");
    sandbox.set_env("SHELL", shell);
}

#[cfg(not(unix))]
fn install_isolated_shell(_sandbox: &mut Sandbox, _path_dirs: &[&Path]) {}

struct StandInPackageManager {
    log: PathBuf,
    git_fail_once: PathBuf,
    codex_always_fail: PathBuf,
}

impl StandInPackageManager {
    fn stage(sandbox: &mut Sandbox, cli_source: &Path, git_source: &Path) -> Self {
        Self::stage_named(sandbox, PM_NAME, cli_source, git_source)
    }

    fn stage_named(
        sandbox: &mut Sandbox,
        pm_name: &str,
        cli_source: &Path,
        git_source: &Path,
    ) -> Self {
        let pm_bin = sandbox.root.join("pm-bin");
        let shelf = sandbox.root.join("shelf");
        let absent = sandbox.root.join("absent");
        let log = sandbox.root.join("pm.log");
        let git_fail_once = sandbox.root.join("git-fail-once");
        let codex_always_fail = sandbox.root.join("codex-always-fail");
        std::fs::create_dir_all(&pm_bin).expect("pm-bin");
        std::fs::create_dir_all(&shelf).expect("shelf");
        std::fs::create_dir_all(&absent).expect("absent");

        sandbox.write_script(
            &shelf.join("hyprlayer"),
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", sh_path(cli_source)),
        );
        sandbox.write_script(
            &shelf.join("git"),
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", sh_path(git_source)),
        );
        sandbox.write_script(
            &shelf.join("claude"),
            "#!/bin/sh\necho '2.1.330 (Claude Code)'\n",
        );
        sandbox.write_script(
            &shelf.join("codex"),
            "#!/bin/sh\necho 'codex-cli 0.180.0'\n",
        );
        sandbox.write_script(&shelf.join("opencode"), "#!/bin/sh\necho '2.4.0'\n");
        sandbox.write_script(&shelf.join("antigravity"), "#!/bin/sh\necho '1.6.5'\n");

        let script = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{log}'\n\
             install_one() {{\n\
               cp '{shelf}/'\"$1\" '{absent}/'\"$1\"\n\
               [ -f '{shelf}/'\"$1.shell\" ] && cp '{shelf}/'\"$1.shell\" '{absent}/'\"$1.shell\"\n\
               [ -f '{shelf}/'\"$1.exe\" ] && cp '{shelf}/'\"$1.exe\" '{absent}/'\"$1.exe\"\n\
               return 0\n\
             }}\n\
             case \"$*\" in\n\
               --version) echo '1.0.0'; exit 0 ;;\n\
               *hyprlayer*|*Hyprlayer*) install_one hyprlayer ; exit 0 ;;\n\
               *git*|*Git*)\n\
                 if [ -f '{git_fail}' ]; then\n\
                   rm -f '{git_fail}'\n\
                   echo 'permission declined' >&2\n\
                   exit 1\n\
                 fi\n\
                 install_one git\n\
                 exit 0\n\
                 ;;\n\
               *claude*|*Claude*) install_one claude ; exit 0 ;;\n\
               *codex*|*Codex*)\n\
                 if [ -f '{codex_fail}' ]; then\n\
                   echo 'download failed' >&2\n\
                   exit 1\n\
                 fi\n\
                 install_one codex\n\
                 exit 0\n\
                 ;;\n\
               *opencode*|*OpenCode*) install_one opencode ; exit 0 ;;\n\
               *antigravity*|*Antigravity*) install_one antigravity ; exit 0 ;;\n\
             esac\n\
             exit 0\n",
            log = sh_path(&log),
            absent = sh_path(&absent),
            shelf = sh_path(&shelf),
            git_fail = sh_path(&git_fail_once),
            codex_fail = sh_path(&codex_always_fail),
        );
        sandbox.write_script(&pm_bin.join(pm_name), &script);
        sandbox.write_script(&sandbox.root.join("bin").join(pm_name), &script);
        install_isolated_shell(sandbox, &[&pm_bin, &sandbox.root.join("bin")]);

        Self {
            log,
            git_fail_once,
            codex_always_fail,
        }
    }

    fn ran(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

struct StandInSetupCli {
    bin: PathBuf,
    state_dir: PathBuf,
}

impl StandInSetupCli {
    fn stage(sandbox: &Sandbox, version: &str) -> Self {
        let state_dir = sandbox.root.join("standin-cli");
        std::fs::create_dir_all(&state_dir).expect("create standin-cli dir");
        let bin = state_dir.join("hyprlayer");
        let backup_root = sandbox
            .cli_config()
            .parent()
            .expect("cli config dir")
            .join("agent-backups")
            .join("2026-12-27T00-00-00Z");
        std::fs::write(
            state_dir.join("version.txt"),
            format!("hyprlayer {version}\n"),
        )
        .expect("write version.txt");
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = '--version' ]; then cat '{dir}/version.txt'; exit 0; fi\n\
             echo \"$*\" >> '{dir}/calls.log'\n\
             if [ \"$1\" = 'self-update' ]; then\n\
               if [ -f '{dir}/fail-update' ]; then\n\
                 echo 'network timeout' >&2\n\
                 exit 1\n\
               fi\n\
               if [ -f '{dir}/noop-update' ]; then\n\
                 echo 'already up to date'\n\
                 exit 0\n\
               fi\n\
               if [ -f '{dir}/upgrade-to' ]; then\n\
                 cp '{dir}/upgrade-to' '{dir}/version.txt'\n\
                 if [ -f '{dir}/post-upgrade-status.json' ]; then\n\
                   cp '{dir}/post-upgrade-status.json' '{dir}/status.json'\n\
                 fi\n\
                 echo 'updated'\n\
                 exit 0\n\
               fi\n\
             fi\n\
             case \"$1 $2\" in\n\
               'ai status')\n\
                 if [ -f '{dir}/slow-status' ]; then sleep $(cat '{dir}/slow-status'); fi\n\
                 if [ -f '{dir}/fail-status' ]; then\n\
                   echo 'corrupt agent manifest' >&2\n\
                   exit 1\n\
                 fi\n\
                 if [ -f '{dir}/status.json' ]; then\n\
                   cat '{dir}/status.json'\n\
                   exit 0\n\
                 fi\n\
                 ;;\n\
               'ai reinstall')\n\
                 if [ -f '{dir}/slow-link' ]; then sleep 1; fi\n\
                 if [ -f '{dir}/fail-link' ]; then\n\
                   echo 'download failed' >&2\n\
                   exit 1\n\
                 fi\n\
                 if [ -f '{dir}/has-conflicts' ]; then\n\
                   echo 'files are in the way' >&2\n\
                   exit 1\n\
                 fi\n\
                 if [ -f '{dir}/linked-status.json' ]; then\n\
                   cp '{dir}/linked-status.json' '{dir}/status.json'\n\
                 fi\n\
                 echo 'linked'\n\
                 exit 0\n\
                 ;;\n\
               'ai resolve')\n\
                 if [ -f '{dir}/need-reinstall' ]; then\n\
                   echo 'one of the agent files is missing, edited or unreadable' >&2\n\
                   exit 1\n\
                 fi\n\
                 shift 2\n\
                 backup=1\n\
                 replaces=''\n\
                 keeps=''\n\
                 while [ $# -gt 0 ]; do\n\
                   case \"$1\" in\n\
                     --replace) replaces=\"$replaces $2\"; shift 2 ;;\n\
                     --keep) keeps=\"$keeps $2\"; shift 2 ;;\n\
                     --no-backup) backup=0; shift ;;\n\
                     *) shift ;;\n\
                   esac\n\
                 done\n\
                 mkdir -p '{backup}'\n\
                 rep_json=''\n\
                 for p in $replaces; do\n\
                   real_p=\"$p\"\n\
                   case \"$real_p\" in '~/'*) real_p=\"$HOME/${{real_p#\\~/}}\" ;; esac\n\
                   name=$(basename \"$real_p\")\n\
                   json_p=$(printf '%s' \"$p\" | tr '\\\\' '/')\n\
                   if [ \"$backup\" = 1 ] && [ -e \"$real_p\" ]; then\n\
                     cp -R \"$real_p\" '{backup}/'\"$name\"\n\
                     rm -rf \"$real_p\"\n\
                     entry='{{\"path\":\"'\"$json_p\"'\",\"backup\":\"{backup}/'\"$name\"'\"}}'\n\
                   else\n\
                     rm -rf \"$real_p\"\n\
                     entry='{{\"path\":\"'\"$json_p\"'\",\"backup\":null}}'\n\
                   fi\n\
                   if [ -n \"$rep_json\" ]; then rep_json=\"$rep_json,$entry\"; else rep_json=\"$entry\"; fi\n\
                 done\n\
                 keep_json=''\n\
                 for p in $keeps; do\n\
                   json_p=$(printf '%s' \"$p\" | tr '\\\\' '/')\n\
                   entry='\"'\"$json_p\"'\"'\n\
                   if [ -n \"$keep_json\" ]; then keep_json=\"$keep_json,$entry\"; else keep_json=\"$entry\"; fi\n\
                 done\n\
                 rm -f '{dir}/has-conflicts'\n\
                 if [ -f '{dir}/resolved-status.json' ]; then\n\
                   cp '{dir}/resolved-status.json' '{dir}/status.json'\n\
                 fi\n\
                 printf '{{\"replaced\":[%s],\"kept\":[%s],\"installed\":true,\"conflicts\":[]}}\\n' \"$rep_json\" \"$keep_json\"\n\
                 exit 0\n\
                 ;;\n\
             esac\n\
             exec '{real}' \"$@\"\n",
            dir = sh_path(&state_dir),
            backup = sh_path(&backup_root),
            real = sh_path(&sandbox.hyprlayer),
        );
        let bin = sandbox.write_script(&bin, &script);
        Self { bin, state_dir }
    }

    fn write_status(&self, name: &str, linked: &[&str], conflicts: Value) {
        self.write_status_with(name, linked, conflicts, Some(json!([])));
    }

    fn write_status_with(
        &self,
        name: &str,
        linked: &[&str],
        conflicts: Value,
        edited: Option<Value>,
    ) {
        let providers: Vec<Value> = ["claude", "codex", "opencode", "antigravity"]
            .into_iter()
            .zip(["Claude Code", "Codex", "OpenCode", "Antigravity"])
            .map(|(id, label)| json!({ "id": id, "name": label, "linked": linked.contains(&id) }))
            .collect();
        let mut body = json!({
            "agentTool": "Claude + Codex",
            "installed": linked.contains(&"claude") && linked.contains(&"codex"),
            "platforms": [
                { "id": "claude", "name": "Claude Code", "installed": linked.contains(&"claude") },
                { "id": "codex", "name": "Codex", "installed": linked.contains(&"codex") },
            ],
            "assetsVersion": "1.6.7",
            "binaryVersion": "1.6.7",
            "providers": providers,
            "conflicts": conflicts,
        });
        if let Some(edited) = edited {
            body["edited"] = edited;
        }
        std::fs::write(
            self.state_dir.join(format!("{name}.json")),
            body.to_string(),
        )
        .expect("write status json");
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.state_dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

#[test]
fn gpui_onboarding() {
    let io = Io::start();

    #[cfg(feature = "render-capture")]
    if let Ok(mode) = std::env::var("HYPRLAYER_CAPTURE_ONBOARDING")
        && matches!(
            mode.as_str(),
            "only" | "lead" | "changed" | "phase5" | "blanks" | "frames" | "launches"
        )
    {
        capture::run(&io, mode.as_str());
        return;
    }

    let mut sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_onboarding", &sandbox);
    let cli = sandbox.cli_config();
    let held = cli.with_extension("json.held");
    std::fs::rename(&cli, &held).expect("hold CLI config aside");

    let standin_cli = StandInSetupCli::stage(&sandbox, "1.6.7");
    standin_cli.write_status("status", &[], json!([]));
    standin_cli.write_status(
        "linked-status",
        &["claude", "codex", "opencode", "antigravity"],
        json!([]),
    );
    let real_git = sandbox.git.clone();
    let pm = StandInPackageManager::stage(&mut sandbox, &standin_cli.bin, &real_git);

    let absent_cli = absent_path(&sandbox, "hyprlayer");
    let absent_git = absent_path(&sandbox, "git");
    set_override_in_settings(&sandbox, "hyprlayer", &absent_cli);
    set_override_in_settings(&sandbox, "git", &absent_git);

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("a profile with nothing opens the CLIs step and installs required CLIs plus one ticked agent");
    let (shown, d) = shell.wait(SETTLE, |d| {
        step(d) == 1
            && painted(d, "setup")
            && setup(d)["state"]["loading"] == json!(false)
            && setup(d)["state"]["cli"]["state"] == json!("Missing")
            && setup(d)["state"]["git"]["state"] == json!("Missing")
            && setup(d)["state"]["methods"].is_array()
            && painted(d, &format!("setup-install:{PM_ID}"))
    });
    j.guard(
        "the wizard opens at CLIs over no sidebar or status bar, with Next off",
        shown
            && setup(&d)["canContinue"] == json!(false)
            && !painted(&d, "projects")
            && !painted(&d, "status")
            && !painted(&d, "setup-skip"),
        json!({ "step": step(&d), "canContinue": setup(&d)["canContinue"] }),
    );
    let (_, searched) = shell.chord("search.open");
    let window = shell.window;
    let _ = shell.cx.update_window(window.into(), |_, window, cx| {
        window.dispatch_action(Box::new(HelpTour), cx)
    });
    let d = shell.dump();
    j.guard(
        "the shell's commands and Help › Take the tour don't fire during setup",
        !searched
            && d["shell"]["overlay"].is_null()
            && d["tour"]["active"].is_null()
            && d["tour"]["suspended"] == json!(true),
        json!({ "handled": searched, "tour": d["tour"]["active"] }),
    );

    let (ticked, _) = if shown {
        shell.click("setup-agent:claude");
        shell.wait(SETTLE, |d| setup(d)["state"]["ticked"] == json!(["claude"]))
    } else {
        (false, shell.dump())
    };
    let (installed, d) = if ticked {
        shell.click(&format!("setup-install:{PM_ID}"));
        shell.wait(AGENTS, |d| {
            setup(d)["state"]["cli"]["state"] == json!("Ok")
                && setup(d)["state"]["git"]["state"] == json!("Ok")
                && setup(d)["canContinue"] == json!(true)
                && setup(d)["done"]["clis"] == json!(true)
        })
    } else {
        (false, shell.dump())
    };
    let agents = setup(&d)["state"]["agents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let claude_ok = agents.iter().any(|a| {
        a["harness"] == "claude" && a["installed"] == json!(true) && a["linked"] == json!(true)
    });
    let unticked_missing = ["codex", "antigravity", "opencode"].into_iter().all(|h| {
        agents.iter().any(|a| {
            a["harness"] == h && a["installed"] == json!(false) && a["linked"] == json!(true)
        })
    });
    j.guard(
        "one press installs Hyprlayer CLI, Git and Claude Code, links all four agents, and leaves unticked agents alone",
        ticked && installed && agents.len() == 4 && claude_ok && unticked_missing && !cli.exists(),
        json!({ "agentCount": agents.len(), "claudeOk": claude_ok, "untickedMissing": unticked_missing }),
    );

    j.step("Next reaches Lead Engineer, then Thoughts, and Set up finishes setup");
    let (lead_step, d) = if installed {
        shell.click("setup-next");
        shell.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["canContinue"] == json!(true)
        })
    } else {
        (false, shell.dump())
    };
    let equal_lead_cards = [
        "setup-lead-card:claude",
        "setup-lead-card:codex",
        "setup-lead-card:antigravity",
    ]
    .into_iter()
    .filter(|id| painted(&d, id))
    .map(|id| shell.bounds_of(id).map(|b| f32::from(b.size.width)))
    .collect::<Option<Vec<f32>>>()
    .is_some_and(|ws| ws.len() >= 2 && ws.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 1.0));
    j.guard(
        "Lead Engineer preselects Claude Code and enables Next",
        lead_step && setup(&d)["state"]["selected"] == json!("claude") && equal_lead_cards,
        json!({ "selected": setup(&d)["state"]["selected"] }),
    );
    let (thoughts_step, d) = if lead_step {
        shell.click("setup-next");
        shell.wait(SETTLE, |d| {
            step(d) == 3
                && setup(d)["state"]["mode"] == json!("create")
                && setup(d)["state"]["user"] != json!("")
        })
    } else {
        (false, shell.dump())
    };
    let ring = shell.cx.read(|cx| focus_ring("e.g. alice", cx));
    let user = io
        .handle()
        .block_on(j.call(&client, Request::DefaultUsername {}))
        .expect("default_username");
    j.guard(
        "Thoughts proposes creating at ~/thoughts with prefilled name and no focus ring",
        thoughts_step
            && setup(&d)["state"]["user"] == user
            && setup(&d)["state"]["canSubmit"] == json!(true)
            && ring == Some(false)
            && !cli.exists(),
        json!({ "mode": setup(&d)["state"]["mode"], "ring": ring }),
    );
    let (closed, d) = if thoughts_step {
        shell.click("setup-submit");
        shell.wait(SETTLE, |d| d["setup"].is_null())
    } else {
        (false, shell.dump())
    };
    let final_status: SetupStatus = serde_json::from_value(
        io.handle()
            .block_on(j.call(&client, Request::GetSetupStatus {}))
            .expect("get_setup_status"),
    )
    .expect("decode SetupStatus");
    j.guard(
        "Set up writes the config through the CLI, closes the wizard, and marks all three steps done",
        closed
            && painted(&d, "rail-home")
            && cli.exists()
            && SetupStep::ALL.into_iter().all(|s| step_done(s, &final_status)),
        json!({
            "closed": closed,
            "done": [
                step_done(SetupStep::Clis, &final_status),
                step_done(SetupStep::Lead, &final_status),
                step_done(SetupStep::Thoughts, &final_status),
            ]
        }),
    );

    j.step("Re-run setup on a finished profile opens at CLIs and reaches Thoughts with Keep current setup");
    let (btn, _) = if closed {
        shell.nav(|n, _, cx| n.go(hyprlayer_desktop::navigation::Route::Settings, cx));
        shell.wait(SETTLE, |d| painted(d, "settings:general:rerun-setup"))
    } else {
        (false, shell.dump())
    };
    let (rerun_clis, _) = if btn {
        shell.click("settings:general:rerun-setup");
        shell.wait(SETTLE, |d| {
            step(d) == 1 && setup(d)["canContinue"] == json!(true)
        })
    } else {
        (false, shell.dump())
    };
    let (rerun_lead, _) = if rerun_clis {
        shell.click("setup-next");
        shell.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["canContinue"] == json!(true)
        })
    } else {
        (false, shell.dump())
    };
    let (rerun_thoughts, d) = if rerun_lead {
        shell.click("setup-next");
        shell.wait(SETTLE, |d| {
            step(d) == 3 && setup(d)["state"]["configured"] == json!(true)
        })
    } else {
        (false, shell.dump())
    };
    j.guard(
        "Re-run walks CLIs -> Lead -> Thoughts and offers Keep current setup",
        btn && rerun_clis && rerun_lead && rerun_thoughts && painted(&d, "setup-skip"),
        json!({ "step": step(&d), "configured": setup(&d)["state"]["configured"] }),
    );
    if rerun_thoughts {
        shell.click("setup-skip");
        shell.wait(SETTLE, |d| d["setup"].is_null());
    }
    shell.quit();
    drop(server);
    let _ = pm.ran();

    j.step("Git install failure and Try again installs only Git; a failed agent leaves Next on");
    {
        let mut s2 = Sandbox::new();
        let c2 = s2.cli_config();
        std::fs::remove_file(&c2).expect("remove CLI config");
        s2.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s2, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        standin.write_status(
            "linked-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let real_git = s2.git.clone();
        let pm2 = StandInPackageManager::stage(&mut s2, &standin.bin, &real_git);
        std::fs::write(&pm2.git_fail_once, "1").expect("arm git failure");
        std::fs::write(&pm2.codex_always_fail, "1").expect("arm codex failure");
        set_override_in_settings(&s2, "hyprlayer", &absent_path(&s2, "hyprlayer"));
        set_override_in_settings(&s2, "git", &absent_path(&s2, "git"));

        let srv2 = io.handle().block_on(Server::start(&s2));
        let mut sh2 = Shell::open_fresh(&io, &s2);
        let (pm_ready, _) = sh2.wait(SETTLE, |d| {
            step(d) == 1 && painted(d, &format!("setup-install:{PM_ID}"))
        });
        let (codex_ticked, _) = if pm_ready {
            sh2.click("setup-agent:codex");
            sh2.wait(SETTLE, |d| setup(d)["state"]["ticked"] == json!(["codex"]))
        } else {
            (false, sh2.dump())
        };
        let (failed, d) = if codex_ticked {
            sh2.click(&format!("setup-install:{PM_ID}"));
            sh2.wait(AGENTS, |d| {
                setup(d)["state"]["installing"] == json!(false)
                    && setup(d)["state"]["cli"]["state"] == json!("Ok")
                    && setup(d)["state"]["git"]["state"] == json!("Missing")
                    && painted(d, "setup-install-retry")
            })
        } else {
            (false, sh2.dump())
        };
        let before_retry = pm2.ran().len();
        let (retried, d2) = if failed {
            sh2.click("setup-install-retry");
            sh2.wait(AGENTS, |d| {
                setup(d)["state"]["installing"] == json!(false)
                    && setup(d)["state"]["git"]["state"] == json!("Ok")
                    && setup(d)["canContinue"] == json!(true)
            })
        } else {
            (false, sh2.dump())
        };
        let after_runs: Vec<String> = pm2.ran().into_iter().skip(before_retry).collect();
        let cli_not_rerun = retried
            && !after_runs
                .iter()
                .any(|line| line.to_lowercase().contains("hyprlayer"));
        let codex_still_failed = setup(&d2)["state"]["failures"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x["kind"] == "codex"));
        sh2.quit();
        drop(srv2);

        // windows: yay in-terminal installs only exist in Linux's package manager list
        #[cfg(target_os = "linux")]
        let yay_terminal_ok = {
            let mut s_yay = Sandbox::new();
            std::fs::remove_file(s_yay.cli_config()).expect("remove CLI config");
            let standin_yay = StandInSetupCli::stage(&s_yay, "1.6.7");
            standin_yay.write_status(
                "status",
                &["claude", "codex", "opencode", "antigravity"],
                json!([]),
            );
            standin_yay.write_status(
                "linked-status",
                &["claude", "codex", "opencode", "antigravity"],
                json!([]),
            );
            let real_git_yay = s_yay.git.clone();
            let pm_yay = StandInPackageManager::stage_named(
                &mut s_yay,
                "yay",
                &standin_yay.bin,
                &real_git_yay,
            );
            set_override_in_settings(&s_yay, "hyprlayer", &absent_path(&s_yay, "hyprlayer"));
            set_override_in_settings(&s_yay, "git", &absent_path(&s_yay, "git"));

            let srv_yay = io.handle().block_on(Server::start(&s_yay));
            let mut sh_yay = Shell::open_fresh(&io, &s_yay);
            let (yay_ready, _) =
                sh_yay.wait(SETTLE, |d| step(d) == 1 && painted(d, "setup-install:yay"));
            let (term_done, _) = if yay_ready {
                sh_yay.click("setup-install:yay");
                sh_yay.wait(AGENTS, |d| {
                    setup(d)["state"]["terminal"].is_object()
                        && setup(d)["state"]["terminalExited"] == json!(true)
                })
            } else {
                (false, sh_yay.dump())
            };
            let (next_on, _) = if term_done {
                sh_yay.wait(SETTLE, |d| {
                    setup(d)["state"]["cli"]["state"] == json!("Ok")
                        && setup(d)["state"]["git"]["state"] == json!("Ok")
                        && setup(d)["canContinue"] == json!(true)
                })
            } else {
                (false, sh_yay.dump())
            };
            let ran = pm_yay.ran();
            let ran_both = ran.iter().any(|l| l.contains("hyprlayer"))
                && ran.iter().any(|l| l.contains("git"));
            sh_yay.quit();
            drop(srv_yay);
            yay_ready && term_done && next_on && ran_both
        };
        #[cfg(not(target_os = "linux"))]
        let yay_terminal_ok = true;

        j.guard(
            "failed Git blocks Next, Try again skips already-installed CLI, and failed Codex leaves Next on",
            failed
                && setup(&d)["canContinue"] == json!(false)
                && retried
                && cli_not_rerun
                && codex_still_failed
                && setup(&d2)["canContinue"] == json!(true)
                && yay_terminal_ok,
            json!({ "cliNotRerun": cli_not_rerun, "codexFailed": codex_still_failed }),
        );
    }

    j.step("only Git missing blocks Next with no Skip, then PATH appearance and Locate each enable Next");
    {
        let s3 = Sandbox::new();
        std::fs::remove_file(s3.cli_config()).expect("remove CLI config");
        s3.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s3, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s3, "hyprlayer", &standin.bin);
        let missing_git_stem = s3.root.join("absent").join("git");
        let missing_git = absent_path(&s3, "git");
        set_override_in_settings(&s3, "git", &missing_git);

        let srv3 = io.handle().block_on(Server::start(&s3));
        let mut sh3 = Shell::open_fresh(&io, &s3);
        let (blocked, d) = sh3.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["loading"] == json!(false)
                && setup(d)["state"]["cli"]["state"] == json!("Ok")
                && setup(d)["state"]["git"]["state"] == json!("Missing")
        });
        let no_skip_and_off =
            blocked && !painted(&d, "setup-skip") && setup(&d)["canContinue"] == json!(false);

        let watch_dir = s3.root.join("git-on-path");
        std::fs::create_dir_all(&watch_dir).expect("watch dir");
        remove_override_in_settings(&s3, "git");
        let real_git = s3.git.clone();
        let w = wizard(&sh3).expect("wizard");
        sh3.cx.update(|cx| {
            w.update(cx, |w, cx| {
                w.set_override(BinaryKind::Git, real_git.display().to_string(), cx)
            })
        });
        let (via_locate, _) = sh3.wait(SETTLE, |d| {
            setup(d)["state"]["git"]["state"] == json!("Ok")
                && setup(d)["canContinue"] == json!(true)
        });
        sh3.cx.update(|cx| {
            w.update(cx, |w, cx| {
                w.set_override(BinaryKind::Git, missing_git.display().to_string(), cx)
            })
        });
        let (off_again, _) = sh3.wait(SETTLE, |d| {
            setup(d)["state"]["git"]["state"] == json!("Missing")
                && setup(d)["canContinue"] == json!(false)
        });
        std::fs::create_dir_all(s3.root.join("absent")).expect("create absent dir");
        s3.write_script(
            &missing_git_stem,
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", sh_path(&s3.git)),
        );
        let win = sh3.window;
        let _ = sh3.cx.update_window(win.into(), |_, window, cx| {
            w.update(cx, |w, cx| w.redetect(window, cx));
        });
        let (via_path, _) = sh3.wait(SETTLE, |d| {
            setup(d)["state"]["git"]["state"] == json!("Ok")
                && setup(d)["canContinue"] == json!(true)
        });
        j.guard(
            "only Git missing has no Skip, Next is off, and both Locate and PATH appearance turn Next on",
            no_skip_and_off && via_locate && off_again && via_path,
            json!({ "noSkipAndOff": no_skip_and_off, "viaLocate": via_locate, "viaPath": via_path }),
        );
        sh3.quit();
        drop(srv3);
    }

    j.step("only an outdated Codex lets Lead be skipped to reach Thoughts");
    {
        let s4 = Sandbox::new();
        std::fs::remove_file(s4.cli_config()).expect("remove CLI config");
        let standin = StandInSetupCli::stage(&s4, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s4, "hyprlayer", &standin.bin);
        s4.stage_tool("codex", "#!/bin/sh\necho 'codex-cli 0.160.0'\n");

        let srv4 = io.handle().block_on(Server::start(&s4));
        let mut sh4 = Shell::open_fresh(&io, &s4);
        let (at_lead, d) = sh4.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["state"]["showSkip"] == json!(true)
        });
        sh4.click("setup-skip");
        let (at_thoughts, _) = sh4.wait(SETTLE, |d| step(d) == 3);
        j.guard(
            "Lead opens with Codex too old, Next off, Skip for now shown, and Skip reaches Thoughts",
            at_lead
                && setup(&d)["canContinue"] == json!(false)
                && setup(&d)["state"]["need"]["kind"] == json!("update")
                && painted(&d, "setup-skip")
                && at_thoughts,
            json!({ "need": setup(&d)["state"]["need"], "atThoughts": at_thoughts }),
        );
        sh4.quit();
        drop(srv4);
    }

    j.step("agent linking failure shows Try again on CLIs and still allows Next");
    {
        let s5 = Sandbox::new();
        std::fs::remove_file(s5.cli_config()).expect("remove CLI config");
        s5.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s5, "1.6.7");
        standin.write_status("status", &[], json!([]));
        std::fs::write(standin.state_dir.join("fail-link"), "1").expect("arm link fail");
        set_override_in_settings(&s5, "hyprlayer", &standin.bin);

        let srv5 = io.handle().block_on(Server::start(&s5));
        let mut sh5 = Shell::open_fresh(&io, &s5);
        let (failed, d) = sh5.wait(AGENTS, |d| {
            step(d) == 1
                && setup(d)["state"]["linkError"].is_string()
                && painted(d, "setup-link-retry")
                && setup(d)["canContinue"] == json!(true)
        });
        sh5.click("setup-next");
        let (advanced, _) = sh5.wait(SETTLE, |d| step(d) == 2);
        j.guard(
            "linking failure shows Try again and Next advances to Lead",
            failed && advanced,
            json!({ "linkError": setup(&d)["state"]["linkError"], "advanced": advanced }),
        );
        sh5.quit();
        drop(srv5);
    }

    j.step("conflicts stay untouched before Apply, link defaults to Keep mine, reinstall failure preserves choices, and resolution persists across restart");
    {
        let s6 = Sandbox::new();
        std::fs::remove_file(s6.cli_config()).expect("remove CLI config");
        s6.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let agents_dir = s6.home.join(".claude").join("agents");
        let skills_dir = s6.home.join(".claude").join("skills");
        let link_folder = s6.home.join(".agents");
        std::fs::create_dir_all(&agents_dir).expect("agents dir");
        std::fs::create_dir_all(&skills_dir).expect("skills dir");
        let file1 = agents_dir.join("adjudicator.md");
        let file2 = skills_dir.join("create_plan");
        let sentinel1 = b"user-adjudicator-bytes\n";
        let sentinel2 = b"user-create-plan-bytes\n";
        std::fs::write(&file1, sentinel1).expect("write conflict 1");
        std::fs::write(&file2, sentinel2).expect("write conflict 2");

        let standin = StandInSetupCli::stage(&s6, "1.6.7");
        std::fs::write(standin.state_dir.join("has-conflicts"), "1").expect("mark conflicts");
        std::fs::write(standin.state_dir.join("need-reinstall"), "1").expect("arm reinstall error");
        standin.write_status(
            "status",
            &["codex"],
            json!([
                {
                    "path": file1.display().to_string(),
                    "kind": "file",
                    "kept": false,
                    "affects": ["claude"]
                },
                {
                    "path": file2.display().to_string(),
                    "kind": "file",
                    "kept": false,
                    "affects": ["claude", "opencode", "antigravity"]
                },
                {
                    "path": link_folder.display().to_string(),
                    "kind": "link",
                    "kept": false,
                    "affects": ["opencode", "antigravity"]
                }
            ]),
        );
        standin.write_status(
            "resolved-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s6, "hyprlayer", &standin.bin);

        let srv6 = io.handle().block_on(Server::start(&s6));
        let mut sh6 = Shell::open_fresh(&io, &s6);
        sh6.resize(1180.0, 620.0);
        let (small_shown, _) = sh6.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["conflicts"]
                    .as_array()
                    .is_some_and(|c| c.len() == 3)
        });
        sh6.press_key("enter");
        let (kb_reached_lead, _) = sh6.wait(SETTLE, |d| step(d) == 2);
        sh6.click("setup-back");
        sh6.wait(SETTLE, |d| step(d) == 1);
        sh6.scroll(gpui::point(gpui::px(380.0), gpui::px(310.0)), -30.0);
        let (scrolled_next, _) = sh6.wait(SETTLE, |d| painted(d, "setup-next"));
        let next_in_small = sh6
            .bounds_of("setup-next")
            .is_some_and(|b| f32::from(b.top()) >= 0.0 && f32::from(b.bottom()) <= 621.0);
        sh6.click("setup-next");
        let (scroll_reached_lead, _) = sh6.wait(SETTLE, |d| step(d) == 2);
        sh6.click("setup-back");
        sh6.wait(SETTLE, |d| step(d) == 1);
        sh6.resize(1280.0, 900.0);
        let (shown, d) = sh6.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["conflicts"]
                    .as_array()
                    .is_some_and(|c| c.len() == 3)
                && painted(d, "setup-conflict-apply")
        });
        let untouched_before = bytes(&file1).as_deref() == Some(sentinel1)
            && bytes(&file2).as_deref() == Some(sentinel2);
        let (kept_selected, _) = if shown {
            sh6.click("setup-conflict-keep:2");
            sh6.wait(SETTLE, |d| {
                setup(d)["state"]["conflicts"][2]["choice"] == json!("keep")
            })
        } else {
            (false, sh6.dump())
        };
        let (needs_reinstall, d_err) = if kept_selected {
            sh6.click("setup-conflict-apply");
            sh6.wait(SETTLE, |d| {
                painted(d, "setup-conflict-reinstall")
                    && setup(d)["state"]["conflicts"][2]["choice"] == json!("keep")
            })
        } else {
            (false, sh6.dump())
        };
        std::fs::remove_file(standin.state_dir.join("need-reinstall")).expect("disarm reinstall");
        let (repaired, _) = if needs_reinstall {
            sh6.click("setup-conflict-reinstall");
            sh6.wait(SETTLE, |d| {
                !painted(d, "setup-conflict-reinstall")
                    && setup(d)["state"]["conflicts"][0]["choice"] == json!("keep")
                    && setup(d)["state"]["conflicts"][1]["choice"] == json!("replace")
                    && setup(d)["state"]["conflicts"][2]["choice"] == json!("keep")
            })
        } else {
            (false, sh6.dump())
        };
        let (resolved, d2) = if repaired {
            sh6.click("setup-conflict-apply");
            sh6.wait(SETTLE, |d| {
                setup(d)["done"]["clis"] == json!(true)
                    && setup(d)["state"]["backupNotice"]["count"] == json!(1)
                    && painted(d, "setup-show-backup")
            })
        } else {
            (false, sh6.dump())
        };
        let backup_file = s6
            .cli_config()
            .parent()
            .expect("cli dir")
            .join("agent-backups")
            .join("2026-12-27T00-00-00Z")
            .join("adjudicator.md");
        let backup_ok = bytes(&backup_file).as_deref() == Some(sentinel1);
        let kept_ok = bytes(&file2).as_deref() == Some(sentinel2);
        let mut sh6 = sh6.reopen(&io, &s6);
        let (still_done, _) = if resolved {
            sh6.wait(SETTLE, |d| {
                setup(d)["done"]["clis"] == json!(true) && step(d) == 2
            })
        } else {
            (false, sh6.dump())
        };
        j.guard(
            "conflicts stay untouched before Apply, link defaults to Keep mine, reinstall error keeps choices, backup holds original bytes, and CLIs stays done after restart",
            shown
                && small_shown
                && kb_reached_lead
                && scrolled_next
                && next_in_small
                && scroll_reached_lead
                && untouched_before
                && kept_selected
                && needs_reinstall
                && setup(&d_err)["state"]["conflicts"][2]["choice"] == json!("keep")
                && repaired
                && resolved
                && backup_ok
                && kept_ok
                && still_done,
            json!({
                "untouchedBefore": untouched_before,
                "smallKeyboardNext": kb_reached_lead,
                "smallScrollNext": scrolled_next && next_in_small && scroll_reached_lead,
                "needsReinstall": needs_reinstall,
                "repaired": repaired,
                "backupOk": backup_ok,
                "keptOk": kept_ok,
                "stillDone": still_done,
                "backupNotice": setup(&d2)["state"]["backupNotice"],
                "initialChoices": setup(&d)["state"]["conflicts"]
                    .as_array()
                    .map(|arr| arr.iter().map(|c| json!({ "kind": c["kind"], "choice": c["choice"] })).collect::<Vec<_>>()),
            }),
        );
        sh6.quit();
        drop(srv6);
    }

    j.step("starting steps: both CLIs with one linked agent opens Lead; with no agent opens CLIs with Next on");
    {
        let s7 = Sandbox::new();
        std::fs::remove_file(s7.cli_config()).expect("remove CLI config");
        let standin = StandInSetupCli::stage(&s7, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s7, "hyprlayer", &standin.bin);

        let srv7 = io.handle().block_on(Server::start(&s7));
        let mut sh7 = Shell::open_fresh(&io, &s7);
        let (no_agent_clis, _) = sh7.wait(SETTLE, |d| {
            step(d) == 1 && setup(d)["canContinue"] == json!(true)
        });
        sh7.quit();
        drop(srv7);

        let s7b = Sandbox::new();
        std::fs::remove_file(s7b.cli_config()).expect("remove CLI config");
        let standin_b = StandInSetupCli::stage(&s7b, "1.6.7");
        standin_b.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s7b, "hyprlayer", &standin_b.bin);
        s7b.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let srv7b = io.handle().block_on(Server::start(&s7b));
        let mut sh7b = Shell::open_fresh(&io, &s7b);
        let (one_agent_lead, _) = sh7b.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["done"]["clis"] == json!(true)
        });
        j.guard(
            "both CLIs + no agent opens CLIs with Next on; both CLIs + one linked agent opens Lead",
            no_agent_clis && one_agent_lead,
            json!({ "noAgentClis": no_agent_clis, "oneAgentLead": one_agent_lead }),
        );
        sh7b.quit();
        drop(srv7b);
    }

    j.step(
        "a server without setup_status shows Update the server and makes no setup or install call",
    );
    {
        let mut s8 = Sandbox::new();
        std::fs::remove_file(s8.cli_config()).expect("remove CLI config");
        let standin = StandInSetupCli::stage(&s8, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let real_git = s8.git.clone();
        let pm8 = StandInPackageManager::stage(&mut s8, &standin.bin, &real_git);
        set_override_in_settings(&s8, "hyprlayer", &standin.bin);

        let srv8 = io.handle().block_on(Server::start(&s8));
        let mut sh8 = Shell::open_fresh(&io, &s8);
        sh8.wait(SETTLE, |d| {
            painted(d, "setup")
                && setup(d)["state"]["loading"] == json!(false)
                && setup(d)["state"]["linking"] == json!(false)
                && setup(d)["state"]["agents"][0]["linked"] == json!(true)
                && setup(d)["state"]["methods"].is_array()
        });
        let settled_deadline = std::time::Instant::now() + SETTLE;
        while !sh8
            .cx
            .read(|cx| sh8.desktop.read(cx).setup_status.read(cx).settled())
            && std::time::Instant::now() < settled_deadline
        {
            sh8.wait(Duration::from_millis(50), |_| false);
        }
        sh8.link().hide_features(&["setup_status"]);
        let calls_file = standin.state_dir.join("calls.log");
        let pm_log = pm8.log.clone();
        let mut sh8 = sh8.reopen_after(&io, &s8, |_| {
            let _ = std::fs::remove_file(&calls_file);
            let _ = std::fs::remove_file(&pm_log);
        });
        let (old_server, d) = sh8.wait(SETTLE, |d| {
            setup(d)["unsupported"] == json!(true) && painted(d, "setup-update-server")
        });
        let ai_calls = standin
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("ai "))
            .count();
        let pm_calls = pm8.ran().len();
        sh8.click("setup-update-server");
        let (confirm_shown, d_conf) = sh8.wait(SETTLE, |d| {
            d["hosts"]["model"]["confirm"]["kind"] == json!("barUpdate")
                && painted(d, "hosts-update-confirm")
        });
        let not_stopped_yet = d_conf["hosts"]["model"]["updating"] == json!(false);
        sh8.press_key("escape");
        let (esc_kept_setup, _) = sh8.wait(SETTLE, |d| {
            d["hosts"]["model"]["confirm"].is_null() && setup(d)["unsupported"] == json!(true)
        });
        sh8.click("setup-update-server");
        sh8.wait(SETTLE, |d| painted(d, "hosts-update-confirm"));
        sh8.click("hosts-update-confirm");
        let (update_err_shown, d_err) = sh8.wait(SETTLE, |d| {
            setup(d)["updateServer"]["error"].is_string()
                && setup(d)["updateServer"]["updating"] == json!(false)
        });
        j.guard(
            "Update the server asks to confirm, Esc closes only the dialog, and failure shows on screen",
            old_server
                && setup(&d)["state"]["methods"].is_null()
                && ai_calls == 0
                && pm_calls == 0
                && confirm_shown
                && not_stopped_yet
                && esc_kept_setup
                && update_err_shown,
            json!({
                "unsupported": setup(&d)["unsupported"],
                "methodsNull": setup(&d)["state"]["methods"].is_null(),
                "aiCalls": ai_calls,
                "pmCalls": pm_calls,
                "confirmShown": confirm_shown,
                "notStoppedYet": not_stopped_yet,
                "escKeptSetup": esc_kept_setup,
                "updateErrShown": setup(&d_err)["updateServer"]["error"].is_string(),
            }),
        );
        sh8.quit();
        drop(srv8);
    }

    j.step("Return on Thoughts respects focused Skip for now and never overwrites a configured non-git backend");
    {
        let s_skip = Sandbox::new();
        let cli_skip = s_skip.cli_config();
        std::fs::remove_file(&cli_skip).expect("remove CLI config");
        s_skip.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s_skip, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s_skip, "hyprlayer", &standin.bin);

        let srv_skip = io.handle().block_on(Server::start(&s_skip));
        let mut sh_skip = Shell::open_fresh(&io, &s_skip);
        sh_skip.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["canContinue"] == json!(true)
        });
        sh_skip.click("setup-next");
        let (at_thoughts, _) = sh_skip.wait(SETTLE, |d| {
            step(d) == 3
                && setup(d)["state"]["canSubmit"] == json!(true)
                && painted(d, "setup-skip")
        });
        sh_skip.press_key("shift-tab");
        sh_skip.press_key("shift-tab");
        sh_skip.press_key("enter");
        let (skipped_closed, _) = sh_skip.wait(SETTLE, |d| d["setup"].is_null());
        let skip_wrote_nothing = !cli_skip.exists() && !s_skip.home.join("thoughts").exists();
        sh_skip.quit();
        drop(srv_skip);

        let s_notion = Sandbox::new();
        let cli_notion = s_notion.cli_config();
        let mut cfg = s_notion.read_json(&cli_notion);
        cfg["thoughts"] = json!({
            "user": "e2e",
            "backend": {
                "kind": "notion",
                "parentPageId": "page-123"
            },
            "repoMappings": {}
        });
        std::fs::write(
            &cli_notion,
            serde_json::to_vec_pretty(&cfg).expect("encode notion config"),
        )
        .expect("write notion config");
        let before_notion = bytes(&cli_notion);
        s_notion.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin_n = StandInSetupCli::stage(&s_notion, "1.6.7");
        standin_n.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s_notion, "hyprlayer", &standin_n.bin);

        let srv_n = io.handle().block_on(Server::start(&s_notion));
        let mut sh_n = Shell::open_fresh(&io, &s_notion);
        sh_n.wait(SETTLE, |d| painted(d, "rail-home"));
        let desktop = sh_n.desktop.clone();
        let win = sh_n.window;
        let _ = sh_n.cx.update_window(win.into(), |_, window, cx| {
            desktop.update(cx, |d, cx| {
                d.open_setup(
                    hyprlayer_client::setup::SetupStart::At(SetupStep::Thoughts),
                    window,
                    cx,
                );
            });
        });
        let (notion_thoughts, d_n) = sh_n.wait(SETTLE, |d| {
            step(d) == 3
                && setup(d)["state"]["configured"] == json!(true)
                && setup(d)["state"]["probed"] == json!(true)
                && painted(d, "setup-skip")
        });
        let empty_create = setup(&d_n)["state"]["create"] == json!("")
            && setup(&d_n)["state"]["canSubmit"] == json!(false);
        sh_n.press_key("enter");
        sh_n.advance_clock(Duration::from_millis(200));
        let d_after_bare = sh_n.dump();
        let bare_did_nothing = step(&d_after_bare) == 3
            && bytes(&cli_notion) == before_notion
            && !s_notion.home.join("thoughts").exists();
        sh_n.press_key("shift-tab");
        sh_n.press_key("enter");
        let (kept_closed, _) = sh_n.wait(SETTLE, |d| d["setup"].is_null());
        let notion_preserved = bytes(&cli_notion) == before_notion;
        j.guard(
            "Return on focused Skip declines without writing, and Notion backend leaves Location empty and untouched",
            at_thoughts
                && skipped_closed
                && skip_wrote_nothing
                && notion_thoughts
                && empty_create
                && bare_did_nothing
                && kept_closed
                && notion_preserved,
            json!({
                "skipWroteNothing": skip_wrote_nothing,
                "emptyCreate": empty_create,
                "bareDidNothing": bare_did_nothing,
                "keptClosed": kept_closed,
                "notionPreserved": notion_preserved,
            }),
        );
        sh_n.quit();
        drop(srv_n);
    }

    j.step("agentsError, edited agent files, and agent_files_unchecked each offer recovery");
    {
        let s9 = Sandbox::new();
        std::fs::remove_file(s9.cli_config()).expect("remove CLI config");
        s9.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s9, "1.6.7");
        std::fs::write(standin.state_dir.join("fail-status"), "1").expect("arm fail-status");
        standin.write_status_with(
            "status",
            &[],
            json!([]),
            Some(
                json!([{ "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] }]),
            ),
        );
        standin.write_status(
            "linked-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s9, "hyprlayer", &standin.bin);

        let srv9 = io.handle().block_on(Server::start(&s9));
        let mut sh9 = Shell::open_fresh(&io, &s9);
        let (agents_err, _) = sh9.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["agentsError"].is_string()
                && painted(d, "setup-agents-error-retry")
        });
        std::fs::remove_file(standin.state_dir.join("fail-status")).expect("clear fail-status");
        sh9.click("setup-agents-error-retry");
        let (edited_shown, d_ed) = sh9.wait(SETTLE, |d| {
            setup(d)["state"]["agentsError"].is_null()
                && setup(d)["state"]["editedPaths"]
                    .as_array()
                    .is_some_and(|p| p.len() == 1)
                && painted(d, "setup-replace-edited")
        });
        standin.write_status_with(
            "status",
            &[],
            json!([]),
            Some(json!([
                { "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] },
                { "path": "~/.claude/agents/adjudicator.md", "affects": ["claude"] }
            ])),
        );
        sh9.click("setup-replace-edited");
        let (edited_changed, d_ch) = sh9.wait(SETTLE, |d| {
            setup(d)["state"]["editedChanged"] == json!(true)
                && setup(d)["state"]["editedPaths"]
                    .as_array()
                    .is_some_and(|p| p.len() == 2)
        });
        sh9.click("setup-replace-edited");
        let (edited_fixed, _) = sh9.wait(AGENTS, |d| {
            setup(d)["done"]["clis"] == json!(true)
                && setup(d)["state"]["editedPaths"]
                    .as_array()
                    .is_some_and(|p| p.is_empty())
                && setup(d)["state"]["editedChanged"] == json!(false)
        });
        sh9.quit();
        drop(srv9);

        let s10 = Sandbox::new();
        std::fs::remove_file(s10.cli_config()).expect("remove CLI config");
        s10.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin10 = StandInSetupCli::stage(&s10, "1.6.7");
        standin10.write_status_with("status", &[], json!([]), None);
        standin10.write_status(
            "linked-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s10, "hyprlayer", &standin10.bin);

        let srv10 = io.handle().block_on(Server::start(&s10));
        let mut sh10 = Shell::open_fresh(&io, &s10);
        let (unchecked_shown, _) = sh10.wait(AGENTS, |d| {
            step(d) == 1
                && setup(d)["state"]["uncheckedError"].is_string()
                && painted(d, "setup-unchecked-retry")
                && painted(d, "setup-reinstall-anyway")
        });
        sh10.click("setup-reinstall-anyway");
        let (reinstalled, _) = sh10.wait(AGENTS, |d| {
            setup(d)["done"]["clis"] == json!(true) && setup(d)["state"]["uncheckedError"].is_null()
        });
        j.guard(
            "agentsError retries cleanly, edited files report list changes and replace once confirmed, and agent_files_unchecked offers Reinstall anyway",
            agents_err && edited_shown && edited_changed && edited_fixed && unchecked_shown && reinstalled,
            json!({
                "agentsErr": agents_err,
                "editedCount": setup(&d_ed)["state"]["editedPaths"].as_array().map(|a| a.len()),
                "editedChangedCount": setup(&d_ch)["state"]["editedPaths"].as_array().map(|a| a.len()),
                "editedFixed": edited_fixed,
                "uncheckedShown": unchecked_shown,
                "reinstalled": reinstalled,
            }),
        );
        sh10.quit();
        drop(srv10);
    }

    j.step("auto-open follows both tables across restarts, and Home lists what is left");
    {
        let s11 = Sandbox::new();
        let thoughts_dir = write_ready_thoughts_config(&s11);
        s11.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s11, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&s11, "hyprlayer", &standin.bin);
        set_override_in_settings(&s11, "git", &absent_path(&s11, "git"));
        set_lead_harness_in_settings(&s11, Some("claude"));

        let srv11 = io.handle().block_on(Server::start(&s11));
        let client11 = srv11.client();
        let slow_status = standin.state_dir.join("slow-status");
        std::fs::write(&slow_status, "1").expect("arm slow-status");
        let mut sh11 = Shell::open_fresh(&io, &s11);
        let home_first = std::cell::Cell::new(false);
        let (opened, first) = sh11.wait(SETTLE, |d| {
            home_first.set(home_first.get() || painted(d, "firstrun"));
            painted(d, "setup")
        });
        let loading = setup(&first)["state"]["loading"].clone();
        j.guard(
            "setup is the first page a new profile sees, with its checks done, however long they take",
            opened && !home_first.get() && loading == json!(false),
            json!({ "homeFirst": home_first.get(), "loading": loading }),
        );
        std::fs::remove_file(&slow_status).expect("clear slow-status");
        let (git_opens, _) = sh11.wait(SETTLE, |d| {
            step(d) == 1 && setup(d)["state"]["git"]["state"] == json!("Missing")
        });
        sh11.click("setup-exit");
        let (git_home, d_git_home) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["CLIs"])
                && painted(d, "firstrun:finish-setup")
        });
        let mut sh11 = sh11.reopen(&io, &s11);
        let (git_reopens, _) = sh11.wait(SETTLE, |d| {
            step(d) == 1 && setup(d)["state"]["git"]["state"] == json!("Missing")
        });

        io.handle().block_on(async {
            client11
                .set_binary_override(BinaryKind::Git, None)
                .await
                .expect("restore git override");
        });
        std::fs::write(standin.state_dir.join("fail-status"), "1").expect("arm fail-status");
        let mut sh11 = sh11.reopen(&io, &s11);
        let (link_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["CLIs"])
                && painted(d, "firstrun:finish-setup")
        });

        std::fs::remove_file(standin.state_dir.join("fail-status")).expect("clear fail-status");
        standin.write_status(
            "status",
            &["codex"],
            json!([
                { "path": "~/.claude/agents/adjudicator.md", "kind": "file", "kept": false, "affects": ["claude"] }
            ]),
        );
        let mut sh11 = sh11.reopen(&io, &s11);
        let (conflict_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["CLIs"])
        });

        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let codex_bin = s11.stage_tool("codex", "#!/bin/sh\necho 'codex-cli 0.160.0'\n");
        io.handle().block_on(async {
            let mut app_settings = client11.get_app_settings().await.expect("get settings");
            if let Some(lead) = app_settings.agent_control.lead.as_mut() {
                lead.harness = None;
            }
            client11
                .set_app_settings(app_settings)
                .await
                .expect("clear lead harness");
            client11
                .set_binary_override(
                    BinaryKind::Claude,
                    Some(absent_path(&s11, "claude").display().to_string()),
                )
                .await
                .expect("hide claude");
            client11
                .set_binary_override(BinaryKind::Codex, Some(codex_bin.display().to_string()))
                .await
                .expect("stage old codex");
            client11.redetect_binaries().await.expect("redetect");
        });
        let mut sh11 = sh11.reopen(&io, &s11);
        let (lead_unready_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["Lead Engineer"])
        });

        io.handle().block_on(async {
            client11
                .set_binary_override(BinaryKind::Claude, None)
                .await
                .expect("restore claude");
            client11.redetect_binaries().await.expect("redetect");
        });
        let mut sh11 = sh11.reopen(&io, &s11);
        let (lead_opens, _) = sh11.wait(SETTLE, |d| {
            step(d) == 2
                && setup(d)["done"]["clis"] == json!(true)
                && setup(d)["done"]["thoughts"] == json!(true)
                && setup(d)["canContinue"] == json!(true)
        });
        sh11.click("setup-next");
        let (lead_finished, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(false)
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!([])
        });
        let mut sh11 = sh11.reopen(&io, &s11);
        let (finished_stays_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && painted(d, "firstrun")
                && d["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(false)
        });

        std::fs::remove_dir_all(&thoughts_dir).expect("remove thoughts folder");
        let mut sh11 = sh11.reopen(&io, &s11);
        let (unreachable_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["Thoughts"])
        });

        std::fs::write(s11.cli_config(), "{not valid json").expect("corrupt cli config");
        let mut sh11 = sh11.reopen(&io, &s11);
        let (corrupt_closed, _) = sh11.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["Thoughts"])
                && painted(d, "firstrun:finish-setup")
        });
        sh11.click("firstrun:finish-setup");
        let (corrupt_opens_thoughts, _) = sh11.wait(SETTLE, |d| {
            step(d) == 3 && setup(d)["state"]["canSubmit"] == json!(false)
        });
        sh11.quit();
        drop(srv11);

        j.guard(
            "each row of the auto-open and finished tables holds across restarts",
            git_opens
                && git_home
                && git_reopens
                && link_closed
                && conflict_closed
                && lead_unready_closed
                && lead_opens
                && lead_finished
                && finished_stays_closed
                && unreachable_closed
                && corrupt_closed
                && corrupt_opens_thoughts,
            json!({
                "gitOpens": git_opens,
                "gitHomeSteps": d_git_home["shell"]["dashboard"]["firstRun"]["setupSteps"],
                "gitReopens": git_reopens,
                "linkClosed": link_closed,
                "conflictClosed": conflict_closed,
                "leadUnreadyClosed": lead_unready_closed,
                "leadOpens": lead_opens,
                "finishedStaysClosed": finished_stays_closed,
                "unreachableClosed": unreachable_closed,
                "corruptClosed": corrupt_closed,
                "corruptOpensThoughts": corrupt_opens_thoughts,
            }),
        );
    }

    j.step("with a config and a project, setup stays closed even with no Git or an older server");
    {
        let s12 = Sandbox::new();
        s12.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s12, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let repo = s12.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let srv12 = io.handle().block_on(Server::start(&s12));
        let client12 = srv12.client();
        io.handle().block_on(async {
            onboard_and_import(&mut j, &client12, &s12, &repo).await;
            client12
                .set_binary_override(
                    BinaryKind::Hyprlayer,
                    Some(standin.bin.display().to_string()),
                )
                .await
                .expect("override hyprlayer");
            client12
                .set_binary_override(
                    BinaryKind::Git,
                    Some(absent_path(&s12, "git").display().to_string()),
                )
                .await
                .expect("override git");
        });
        let mut sh12 = Shell::open_fresh(&io, &s12);
        let (home_keeps_panels, d12) = sh12.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["home"]["setup"] == json!(false)
                && d["shell"]["dashboard"]["home"]["panels"].is_object()
                && d["shell"]["dashboard"]["home"]["setupSteps"] == json!(["CLIs"])
                && painted(d, "dashboard:setup")
        });
        sh12.link().hide_features(&["setup_status"]);
        let mut sh12 = sh12.reopen(&io, &s12);
        let (older_with_project_closed, _) = sh12.wait(SETTLE, |d| {
            d["setup"].is_null()
                && d["shell"]["dashboard"]["home"]["setup"] == json!(false)
                && d["shell"]["dashboard"]["home"]["panels"].is_object()
        });
        sh12.link().hide_features(&[]);
        let mut sh12 = sh12.reopen(&io, &s12);
        sh12.wait(SETTLE, |d| {
            d["setup"].is_null() && d["shell"]["dashboard"]["home"]["panels"].is_object()
        });
        io.handle().block_on(async {
            let boot = client12.get_bootstrap().await.expect("bootstrap projects");
            for project in boot.projects {
                client12
                    .remove_project(project.path, false)
                    .await
                    .expect("remove last project");
            }
        });
        let (stays_closed_mid_session, _) = sh12.wait(SETTLE, |d| {
            d["setup"].is_null()
                && painted(d, "firstrun")
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"]
                    .as_array()
                    .is_some_and(|steps| steps.contains(&json!("CLIs")))
        });
        j.guard(
            "config + project keeps setup closed, removing last project never opens setup mid-session, and Home lists CLIs",
            home_keeps_panels && stays_closed_mid_session && older_with_project_closed,
            json!({
                "setup": d12["shell"]["dashboard"]["home"]["setup"],
                "setupSteps": d12["shell"]["dashboard"]["home"]["setupSteps"],
                "staysClosedMidSession": stays_closed_mid_session,
                "olderWithProjectClosed": older_with_project_closed,
            }),
        );
        sh12.quit();
        drop(srv12);
    }

    j.step("Settings agent files settles conflicts, replaces kept and edited files, and handles agentsError");
    {
        let s13 = Sandbox::new();
        s13.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let agents_dir = s13.home.join(".claude").join("agents");
        let skills_dir = s13.home.join(".claude").join("skills");
        std::fs::create_dir_all(&agents_dir).expect("agents dir");
        std::fs::create_dir_all(&skills_dir).expect("skills dir");
        let file1 = agents_dir.join("adjudicator.md");
        let file2 = skills_dir.join("create_plan");
        std::fs::write(&file1, b"settings-personal-1\n").expect("write 1");
        std::fs::write(&file2, b"settings-personal-2\n").expect("write 2");

        let standin = StandInSetupCli::stage(&s13, "1.6.7");
        standin.write_status(
            "status",
            &["codex"],
            json!([
                { "path": "~/.claude/agents/adjudicator.md", "kind": "file", "kept": false, "affects": ["claude"] },
                { "path": "~/.claude/skills/create_plan", "kind": "file", "kept": false, "affects": ["claude", "opencode", "antigravity"] }
            ]),
        );
        standin.write_status(
            "resolved-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([
                { "path": "~/.claude/skills/create_plan", "kind": "file", "kept": true, "affects": ["claude", "opencode", "antigravity"] }
            ]),
        );
        standin.write_status(
            "linked-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let repo = s13.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let srv13 = io.handle().block_on(Server::start(&s13));
        let client13 = srv13.client();
        io.handle().block_on(async {
            onboard_and_import(&mut j, &client13, &s13, &repo).await;
            client13
                .set_binary_override(
                    BinaryKind::Hyprlayer,
                    Some(standin.bin.display().to_string()),
                )
                .await
                .expect("override hyprlayer");
        });
        let mut sh13 = Shell::open(&io, &s13);
        sh13.resize(1280.0, 2200.0);
        sh13.nav(|n, _, cx| {
            n.open_settings(
                hyprlayer_desktop::features::settings::Section::About,
                None,
                cx,
            );
        });
        fn card(d: &Value) -> &Value {
            &d["shell"]["settings"]["page"]["hyprlayer"]
        }
        let (conflicts_shown, _) = sh13.wait(SETTLE, |d| {
            card(d)["conflicts"]
                .as_array()
                .is_some_and(|c| c.len() == 2)
                && painted(d, "settings:general:conflict-apply")
        });
        sh13.click("settings:general:conflict-keep:1");
        sh13.wait(SETTLE, |d| {
            card(d)["conflicts"][1]["choice"] == json!("keep")
        });
        sh13.click("settings:general:conflict-apply");
        let (kept_shown, _) = sh13.wait(SETTLE, |d| {
            card(d)["conflicts"] == json!([])
                && card(d)["kept"].as_array().is_some_and(|k| k.len() == 1)
                && painted(d, "settings:general:kept-replace:0")
                && painted(d, "settings:general:show-backup")
        });
        let kept_bytes_intact = bytes(&file2).as_deref() == Some(b"settings-personal-2\n");
        let backup_dir = s13
            .cli_config()
            .parent()
            .expect("cli config dir")
            .join("agent-backups")
            .join("2026-12-27T00-00-00Z");
        let first_backed_up =
            bytes(&backup_dir.join("adjudicator.md")).as_deref() == Some(b"settings-personal-1\n");

        standin.write_status(
            "resolved-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        sh13.click("settings:general:kept-replace:0");
        let (kept_replaced, _) = sh13.wait(SETTLE, |d| {
            card(d)["kept"] == json!([]) && card(d)["running"].is_null()
        });
        let second_backed_up =
            bytes(&backup_dir.join("create_plan")).as_deref() == Some(b"settings-personal-2\n");

        standin.write_status_with(
            "status",
            &[],
            json!([]),
            Some(
                json!([{ "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] }]),
            ),
        );
        sh13.click("settings:general:repair");
        let (edited_shown, _) = sh13.wait(SETTLE, |d| {
            card(d)["editedPaths"] == json!(["~/.claude/skills/create_plan/SKILL.md"])
                && card(d)["running"].is_null()
                && painted(d, "settings:general:replace-edited")
                && !painted(d, "settings:general:repair")
        });
        let setup_q = sh13
            .cx
            .read(|cx| sh13.desktop.read(cx).setup_status.clone());
        let settled_deadline = std::time::Instant::now() + SETTLE;
        while !sh13.cx.read(|cx| setup_q.read(cx).settled())
            && std::time::Instant::now() < settled_deadline
        {
            sh13.wait(Duration::from_millis(50), |_| false);
        }
        standin.write_status_with(
            "status",
            &[],
            json!([]),
            Some(json!([
                { "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] },
                { "path": "~/.claude/agents/adjudicator.md", "affects": ["claude"] }
            ])),
        );
        sh13.click("settings:general:replace-edited");
        let (edited_changed_shown, _) = sh13.wait(AGENTS, |d| {
            card(d)["editedChanged"] == json!(true)
                && card(d)["editedPaths"]
                    .as_array()
                    .is_some_and(|p| p.len() == 2)
                && card(d)["running"].is_null()
                && painted(d, "settings:general:replace-edited")
        });
        sh13.click("settings:general:replace-edited");
        let (edited_replaced, _) = sh13.wait(AGENTS, |d| {
            card(d)["editedPaths"] == json!([])
                && card(d)["editedChanged"] == json!(false)
                && card(d)["running"].is_null()
        });

        std::fs::write(standin.state_dir.join("fail-status"), "1").expect("arm fail-status");
        sh13.click("settings:general:repair");
        let (agents_err_shown, _) = sh13.wait(SETTLE, |d| {
            card(d)["agentsError"].is_string()
                && card(d)["conflicts"] == json!([])
                && card(d)["kept"] == json!([])
                && painted(d, "settings:general:agents-retry")
        });
        j.guard(
            "Settings settles conflicts, replaces kept and edited files, flags changed edited list, and handles agentsError",
            conflicts_shown
                && kept_shown
                && kept_bytes_intact
                && first_backed_up
                && kept_replaced
                && second_backed_up
                && edited_shown
                && edited_changed_shown
                && edited_replaced
                && agents_err_shown,
            json!({
                "conflictsShown": conflicts_shown,
                "keptShown": kept_shown,
                "keptBytesIntact": kept_bytes_intact,
                "firstBackedUp": first_backed_up,
                "keptReplaced": kept_replaced,
                "secondBackedUp": second_backed_up,
                "editedShown": edited_shown,
                "editedChangedShown": edited_changed_shown,
                "editedReplaced": edited_replaced,
                "agentsErrShown": agents_err_shown,
            }),
        );
        sh13.quit();
        drop(srv13);
    }

    j.step(
        "remote server setup names the server and uses the server browser for Locate and Browse",
    );
    {
        let s14 = Sandbox::new();
        std::fs::remove_file(s14.cli_config()).expect("remove CLI config");
        s14.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s14, "1.6.7");
        standin.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        let remote_bin = s14.home.join("remote-bin");
        let remote_notes = s14.home.join("remote-notes");
        std::fs::create_dir_all(&remote_bin).expect("create remote-bin");
        std::fs::create_dir_all(&remote_notes).expect("create remote-notes");
        let staged_git = s14.write_script(
            &remote_bin.join("git"),
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", sh_path(&s14.git)),
        );
        let git_entry = staged_git
            .file_name()
            .expect("git entry name")
            .to_string_lossy()
            .into_owned();
        set_override_in_settings(&s14, "hyprlayer", &standin.bin);
        set_override_in_settings(&s14, "git", &absent_path(&s14, "git"));

        let srv14 = io.handle().block_on(Server::start(&s14));
        let remote_proxy_dir = s14.root.join("remote-proxy");
        let remote_proxy = Proxy::start(io.handle(), &remote_proxy_dir, s14.socket());
        let ssh = relayed_ssh(
            &s14,
            env!("CARGO_BIN_EXE_relay_ssh"),
            "remote-setup",
            "Host *\n",
        );
        std::fs::write(
            ssh.socket_dir.join("relay-socket"),
            hyprlayer_server::socket::bind_path(&remote_proxy_dir)
                .display()
                .to_string(),
        )
        .expect("route remote ssh through proxy");
        let mut sh14 = Shell::open_as(&io, &s14, "remote-setup", |c| Config {
            target: Target::Remote(Host {
                destination: "dev-server".into(),
                label: "dev-server".into(),
            }),
            ssh: Ssh::new(ssh),
            ..c
        });
        sh14.resize(1280.0, 900.0);
        let (home_ready, _) = sh14.wait(SETTLE, |d| painted(d, "firstrun:finish-setup"));
        sh14.click("firstrun:finish-setup");
        let (remote_clis, d_remote) = sh14.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["remote"] == json!(true)
                && setup(d)["server"] == json!("dev-server")
                && painted(d, "setup-server-label")
                && painted(d, "setup-locate:git")
        });
        sh14.click("setup-locate:git");
        let (locate_opened, _) = sh14.wait(SETTLE, |d| {
            painted(d, "browse") && painted(d, "browse:remote-bin")
        });
        sh14.click("browse:remote-bin");
        let git_row = format!("browse:{git_entry}");
        let (file_listed, _) = sh14.wait(SETTLE, |d| painted(d, &git_row));
        sh14.click(&git_row);
        sh14.click("browse-choose");
        let (git_located, _) = sh14.wait(SETTLE, |d| {
            !painted(d, "browse")
                && setup(d)["state"]["git"]["state"] == json!("Ok")
                && setup(d)["canContinue"] == json!(true)
        });
        sh14.click("setup-next");
        sh14.wait(SETTLE, |d| {
            step(d) == 2 && setup(d)["canContinue"] == json!(true)
        });
        sh14.click("setup-next");
        let (on_thoughts, _) = sh14.wait(SETTLE, |d| {
            step(d) == 3 && painted(d, "setup-browse") && setup(d)["state"]["probed"] == json!(true)
        });
        sh14.click("setup-browse");
        let (folder_opened, _) = sh14.wait(SETTLE, |d| {
            painted(d, "browse") && painted(d, "browse:remote-notes")
        });
        remote_proxy.cut(true);
        sh14.click("browse:remote-notes");
        let (browse_dropped, _) = sh14.wait(SETTLE, |d| {
            painted(d, "browse") && painted(d, "browse-error")
        });
        remote_proxy.cut(false);
        let (browse_recovered, _) = sh14.wait(SETTLE, |d| {
            painted(d, "browse")
                && !painted(d, "browse-error")
                && !painted(d, "browse:remote-notes")
        });
        sh14.click("browse-choose");
        let (folder_picked, d_folder) = sh14.wait(SETTLE, |d| {
            !painted(d, "browse")
                && setup(d)["state"]["create"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("remote-notes"))
        });
        j.guard(
            "remote setup names the server, recovers browse across a disconnect, and picks files and folders",
            home_ready
                && remote_clis
                && locate_opened
                && file_listed
                && git_located
                && on_thoughts
                && folder_opened
                && browse_dropped
                && browse_recovered
                && folder_picked,
            json!({
                "server": setup(&d_remote)["server"],
                "remote": setup(&d_remote)["remote"],
                "gitLocated": git_located,
                "browseRecovered": browse_dropped && browse_recovered,
                "folderPicked": setup(&d_folder)["state"]["create"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("remote-notes")),
            }),
        );
        sh14.quit();
        drop(remote_proxy);
        drop(srv14);
    }

    j.step(
        "Library clicked while setup is still opening stays, and Home keeps the way back to setup",
    );
    {
        let s18 = Sandbox::new();
        std::fs::remove_file(s18.cli_config()).expect("remove CLI config");
        s18.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let standin = StandInSetupCli::stage(&s18, "1.6.7");
        standin.write_status("status", &[], json!([]));
        std::fs::write(standin.state_dir.join("slow-link"), "1").expect("arm slow-link");
        set_override_in_settings(&s18, "hyprlayer", &standin.bin);
        let srv18 = io.handle().block_on(Server::start(&s18));
        let mut sh18 = Shell::open_fresh(&io, &s18);
        let linking = || {
            standin
                .calls()
                .iter()
                .any(|call| call.starts_with("ai reinstall"))
        };
        let deadline = Instant::now() + SETTLE;
        while !linking() && Instant::now() < deadline {
            sh18.dump();
            std::thread::sleep(Duration::from_millis(20));
        }
        let opening = linking() && !painted(&sh18.dump(), "setup");
        sh18.click("rail-library");
        let (pulled_back, _) = sh18.wait(Duration::from_secs(3), |d| painted(d, "setup"));
        sh18.click("rail-home");
        let (way_back, _) = sh18.wait(SETTLE, |d| painted(d, "firstrun:finish-setup"));
        j.guard(
            "setup does not open over the Library, and Home offers to finish it",
            opening && !pulled_back && way_back,
            json!({ "opening": opening, "pulledBack": pulled_back, "wayBack": way_back }),
        );
        sh18.quit();
        drop(srv18);
    }

    j.step("CLI 1.6.7 update offer: optional leaves Next on beside conflicts, required holds Next, and updating upgrades the CLI");
    {
        let mut s15 = Sandbox::new();
        std::fs::remove_file(s15.cli_config()).expect("remove CLI config");
        s15.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let agents_dir = s15.home.join(".claude").join("agents");
        std::fs::create_dir_all(&agents_dir).expect("agents dir");
        let conflict_file = agents_dir.join("adjudicator.md");
        std::fs::write(&conflict_file, b"user-adjudicator\n").expect("write conflict file");

        let cli_old = StandInSetupCli::stage(&s15, "1.6.5");
        std::fs::write(cli_old.state_dir.join("upgrade-to"), "hyprlayer 1.6.7\n")
            .expect("write upgrade-to");
        cli_old.write_status(
            "status",
            &["codex"],
            json!([
                {
                    "path": "~/.claude/agents/adjudicator.md",
                    "kind": "file",
                    "kept": false,
                    "affects": ["claude"]
                }
            ]),
        );
        let real_git = s15.git.clone();
        let _pm15 = StandInPackageManager::stage(&mut s15, &cli_old.bin, &real_git);
        set_override_in_settings(&s15, "hyprlayer", &cli_old.bin);

        let srv15 = io.handle().block_on(Server::start(&s15));
        let mut sh15 = Shell::open_fresh(&io, &s15);
        let (opened_s15, d_open) = sh15.wait(SETTLE, |d| {
            !setup(d)["done"].is_null() && (step(d) == 1 || step(d) == 2)
        });
        if opened_s15 && step(&d_open) == 2 {
            sh15.wait(SETTLE, |d| painted(d, "setup-back"));
            sh15.click("setup-back");
        }
        let (init_offer, d_init) = sh15.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["cli"]["update"]["version"] == json!("1.6.7")
                && painted(d, &format!("setup-install:{PM_ID}"))
        });
        let native_required = setup(&d_init)["state"]["cli"]["update"]["required"] == json!(true);
        let (
            optional_offer,
            optional_next_on,
            conflict_waits_for_cli,
            required_offer,
            required_blocks_next,
            mut sh15,
        ) = if !init_offer {
            (false, false, false, false, false, sh15)
        } else if native_required {
            let req_blocks = setup(&d_init)["canContinue"] == json!(false);
            sh15.link().replace_text(
                "\"version\":\"1.6.7\",\"required\":true",
                "\"version\":\"1.6.7\",\"required\":false",
            );
            let mut sh15 = sh15.reopen(&io, &s15);
            let (opt_step, d_step) = sh15.wait(SETTLE, |d| {
                !setup(d)["done"].is_null() && (step(d) == 1 || step(d) == 2)
            });
            if opt_step && step(&d_step) == 2 {
                sh15.wait(SETTLE, |d| painted(d, "setup-back"));
                sh15.click("setup-back");
            }
            let (opt_offer, d_opt) = sh15.wait(SETTLE, |d| {
                step(d) == 1
                    && setup(d)["state"]["cli"]["update"]["version"] == json!("1.6.7")
                    && setup(d)["state"]["cli"]["update"]["required"] == json!(false)
                    && painted(d, &format!("setup-install:{PM_ID}"))
            });
            let opt_next = setup(&d_opt)["canContinue"] == json!(true);
            let waits = !painted(&d_opt, "setup-conflict-apply");
            (opt_offer, opt_next, waits, init_offer, req_blocks, sh15)
        } else {
            let opt_next = setup(&d_init)["canContinue"] == json!(true);
            let waits = !painted(&d_init, "setup-conflict-apply");
            sh15.link().replace_text(
                "\"version\":\"1.6.7\",\"required\":false",
                "\"version\":\"1.6.7\",\"required\":true",
            );
            let mut sh15 = sh15.reopen(&io, &s15);
            let (req_offer, d_req) = sh15.wait(SETTLE, |d| {
                step(d) == 1
                    && setup(d)["state"]["cli"]["update"]["version"] == json!("1.6.7")
                    && setup(d)["state"]["cli"]["update"]["required"] == json!(true)
                    && painted(d, &format!("setup-install:{PM_ID}"))
            });
            let req_blocks = setup(&d_req)["canContinue"] == json!(false);
            (init_offer, opt_next, waits, req_offer, req_blocks, sh15)
        };

        sh15.link().clear_replace_text();
        let (upgraded, _) = if init_offer {
            sh15.click(&format!("setup-install:{PM_ID}"));
            sh15.wait(AGENTS, |d| {
                setup(d)["state"]["cli"]["version"] == json!("1.6.7")
                    && setup(d)["state"]["cli"]["update"].is_null()
                    && setup(d)["canContinue"] == json!(true)
            })
        } else {
            (false, sh15.dump())
        };
        j.guard(
            "optional CLI 1.6.7 offer keeps Next on with conflict gated, required holds Next, and updating upgrades to 1.6.7",
            optional_offer
                && optional_next_on
                && conflict_waits_for_cli
                && required_offer
                && required_blocks_next
                && upgraded,
            json!({
                "optionalOffer": optional_offer,
                "optionalNextOn": optional_next_on,
                "conflictWaitsForCli": conflict_waits_for_cli,
                "requiredOffer": required_offer,
                "requiredBlocksNext": required_blocks_next,
                "upgraded": upgraded,
            }),
        );
        sh15.quit();
        drop(srv15);
    }

    j.step(
        "CLI update that stays old or fails shows Try again, and retrying to 1.6.7 re-links agents",
    );
    {
        let mut s16 = Sandbox::new();
        let _thoughts = write_ready_thoughts_config(&s16);
        s16.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        set_lead_harness_in_settings(&s16, Some("claude"));

        let cli16 = StandInSetupCli::stage(&s16, "1.6.5");
        cli16.write_status("status", &[], json!([]));
        cli16.write_status(
            "linked-status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        cli16.write_status("post-upgrade-status", &[], json!([]));
        std::fs::write(cli16.state_dir.join("upgrade-to"), "hyprlayer 1.6.7\n")
            .expect("write upgrade-to");
        std::fs::write(cli16.state_dir.join("noop-update"), "1").expect("arm noop-update");
        let real_git = s16.git.clone();
        let _pm16 = StandInPackageManager::stage(&mut s16, &cli16.bin, &real_git);
        set_override_in_settings(&s16, "hyprlayer", &cli16.bin);

        let srv16 = io.handle().block_on(Server::start(&s16));
        let sh16 = Shell::open_fresh(&io, &s16);
        sh16.link().replace_text(
            "\"version\":\"1.6.7\",\"required\":false",
            "\"version\":\"1.6.7\",\"required\":true",
        );
        let mut sh16 = sh16.reopen(&io, &s16);
        let (required_opens_setup, _) = sh16.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["cli"]["update"]["required"] == json!(true)
                && setup(d)["canContinue"] == json!(false)
                && painted(d, &format!("setup-install:{PM_ID}"))
        });
        sh16.link().replace_text(
            "\"version\":\"1.6.7\",\"required\":true",
            "\"version\":\"1.6.7\",\"required\":false",
        );
        let mut sh16 = sh16.reopen(&io, &s16);
        let (home_calm_on_165, _) = sh16.wait(SETTLE, |d| {
            d["setup"].is_null()
                && painted(d, "firstrun")
                && d["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(false)
                && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!([])
        });
        let desktop16 = sh16.desktop.clone();
        let _ = sh16.cx.update_window(sh16.window.into(), |_, window, cx| {
            desktop16.update(cx, |d, cx| {
                d.open_setup(
                    hyprlayer_client::setup::SetupStart::At(SetupStep::Clis),
                    window,
                    cx,
                );
            });
        });
        let (wizard_calm_on_165, _) = sh16.wait(AGENTS, |d| {
            step(d) == 1
                && setup(d)["state"]["cli"]["version"] == json!("1.6.5")
                && setup(d)["canContinue"] == json!(true)
                && painted(d, &format!("setup-install:{PM_ID}"))
        });
        let calm_on_165 = home_calm_on_165 && wizard_calm_on_165;
        let no_ai_calls_on_165 = !cli16.calls().iter().any(|line| line.starts_with("ai "));

        let (noop_failed, exit1_failed, retried_and_relinked) = {
            sh16.click(&format!("setup-install:{PM_ID}"));
            let (noop_ok, _) = sh16.wait(AGENTS, |d| {
                setup(d)["state"]["installing"] == json!(false)
                    && setup(d)["state"]["failures"].as_array().is_some_and(|fs| {
                        fs.iter().any(|f| {
                            f["kind"] == json!("hyprlayer")
                                && f["isUpdate"] == json!(true)
                                && f["message"]
                                    .as_str()
                                    .is_some_and(|m| m.contains("1.6.5") && m.contains("1.6.7"))
                        })
                    })
                    && painted(d, "setup-install-retry")
            });

            std::fs::remove_file(cli16.state_dir.join("noop-update")).expect("clear noop-update");
            std::fs::write(cli16.state_dir.join("fail-update"), "1").expect("arm fail-update");
            sh16.click("setup-install-retry");
            let (fail_ok, _) = sh16.wait(AGENTS, |d| {
                setup(d)["state"]["installing"] == json!(false)
                    && setup(d)["state"]["failures"].as_array().is_some_and(|fs| {
                        fs.iter().any(|f| {
                            f["kind"] == json!("hyprlayer")
                                && f["isUpdate"] == json!(true)
                                && f["message"] == json!("The update didn't finish.")
                        })
                    })
                    && painted(d, "setup-install-retry")
            });

            std::fs::remove_file(cli16.state_dir.join("fail-update")).expect("clear fail-update");
            sh16.click("setup-install-retry");
            let (retry_ok, _) = sh16.wait(AGENTS, |d| {
                setup(d)["state"]["cli"]["version"] == json!("1.6.7")
                    && setup(d)["state"]["cli"]["update"].is_null()
                    && setup(d)["state"]["failures"] == json!([])
                    && setup(d)["state"]["agents"][0]["linked"] == json!(true)
            });
            let reinstall_calls = cli16
                .calls()
                .iter()
                .filter(|line| line.starts_with("ai reinstall"))
                .count();
            (noop_ok, fail_ok, retry_ok && reinstall_calls >= 1)
        };

        j.guard(
            "required update auto-opens setup, zero-exit old version and failed update offer Try again, and retrying to 1.6.7 links agents",
            required_opens_setup
                && calm_on_165
                && no_ai_calls_on_165
                && noop_failed
                && exit1_failed
                && retried_and_relinked,
            json!({
                "requiredOpensSetup": required_opens_setup,
                "calmOn165": calm_on_165,
                "noAiCallsOn165": no_ai_calls_on_165,
                "noopFailed": noop_failed,
                "exit1Failed": exit1_failed,
                "retriedAndRelinked": retried_and_relinked,
            }),
        );
        sh16.quit();
        drop(srv16);
    }

    j.step("launching on real CLI 1.6.7 preserves edited agent files and keeps Home and Next calm");
    {
        let s17 = Sandbox::new();
        let _thoughts = write_ready_thoughts_config(&s17);
        s17.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        set_lead_harness_in_settings(&s17, Some("claude"));

        let srv17 = io.handle().block_on(Server::start(&s17));
        let client17 = srv17.client();
        io.handle().block_on(async {
            client17
                .update_agent_bundle()
                .await
                .expect("link agent bundle with real 1.6.7 CLI");
        });
        let first_md = |dir: &Path| {
            std::fs::read_dir(dir)
                .ok()?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .find(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        };
        let cli_version = serde_json::from_str::<Value>(
            &std::fs::read_to_string(s17.cli_config()).expect("read CLI config"),
        )
        .expect("parse CLI config")["agentsInstalledVersion"]
            .as_str()
            .expect("agentsInstalledVersion in CLI config")
            .to_string();
        let store_dir = if cfg!(windows) {
            hyprlayer_e2e::windows_cli::STORE_DIR
        } else {
            "agents"
        };
        let store_agents_dir = s17
            .cli_config()
            .with_file_name(store_dir)
            .join(&cli_version)
            .join("claude")
            .join("agents");
        let agent_file = first_md(&s17.home.join(".claude").join("agents"))
            .or_else(|| first_md(&store_agents_dir))
            .expect("at least one linked agent markdown file");
        let edited_name = agent_file
            .file_name()
            .and_then(|n| n.to_str())
            .expect("agent markdown file name")
            .to_string();
        let marker = "\n<!-- personal edit 1.6.7 -->\n";
        let mut edited_body = std::fs::read_to_string(&agent_file).expect("read agent file");
        edited_body.push_str(marker);
        std::fs::write(&agent_file, &edited_body).expect("write personal edit");

        let mut sh17 = Shell::open_fresh(&io, &s17);
        let setup_q = sh17
            .cx
            .read(|cx| sh17.desktop.read(cx).setup_status.clone());
        let deadline = std::time::Instant::now() + AGENTS;
        while std::time::Instant::now() < deadline {
            sh17.dump();
            if sh17
                .cx
                .read(|cx| setup_q.read(cx).settled() && setup_q.read(cx).last().is_some())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let d_home = sh17.dump();
        let edit_survived_launch =
            std::fs::read_to_string(&agent_file).is_ok_and(|content| content.contains(marker));
        let home_calm = d_home["setup"].is_null()
            && painted(&d_home, "firstrun")
            && d_home["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(false)
            && d_home["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!([]);
        let desktop17 = sh17.desktop.clone();
        let _ = sh17.cx.update_window(sh17.window.into(), |_, window, cx| {
            desktop17.update(cx, |d, cx| {
                d.open_setup(
                    hyprlayer_client::setup::SetupStart::At(SetupStep::Clis),
                    window,
                    cx,
                );
            });
        });
        let lists_edited_file = |paths: &Value| {
            paths.as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|p| p.as_str().is_some_and(|s| s.ends_with(&edited_name)))
            })
        };
        let (wizard_calm, d_wiz) = sh17.wait(SETTLE, |d| {
            step(d) == 1
                && setup(d)["state"]["loading"] == json!(false)
                && setup(d)["canContinue"] == json!(true)
                && setup(d)["state"]["agentsError"].is_null()
                && setup(d)["state"]["conflicts"] == json!([])
                && (cfg!(windows)
                    || (lists_edited_file(&setup(d)["state"]["editedPaths"])
                        && painted(d, "setup-replace-edited")))
        });
        let setup_lists_edited = cfg!(windows)
            || (lists_edited_file(&setup(&d_wiz)["state"]["editedPaths"])
                && painted(&d_wiz, "setup-replace-edited"));
        let edit_survived_wizard =
            std::fs::read_to_string(&agent_file).is_ok_and(|content| content.contains(marker));

        sh17.click("setup-next");
        let (closed_setup, _) = sh17.wait(SETTLE, |d| d["setup"].is_null());
        sh17.resize(1280.0, 2200.0);
        sh17.nav(|n, _, cx| {
            n.open_settings(
                hyprlayer_desktop::features::settings::Section::About,
                None,
                cx,
            );
        });
        let (settings_lists_edited, _) = sh17.wait(SETTLE, |d| {
            let card = &d["shell"]["settings"]["page"]["hyprlayer"];
            d["shell"]["route"]["page"] == json!("settings")
                && (cfg!(windows)
                    || (lists_edited_file(&card["editedPaths"])
                        && painted(d, "settings:general:replace-edited")))
        });
        let edit_survived_settings =
            std::fs::read_to_string(&agent_file).is_ok_and(|content| content.contains(marker));

        j.guard(
            "real CLI 1.6.7 launch, setup, and Settings leave edited agent files intact, keep Home calm, and list the edit",
            home_calm
                && edit_survived_launch
                && wizard_calm
                && setup_lists_edited
                && edit_survived_wizard
                && closed_setup
                && settings_lists_edited
                && edit_survived_settings,
            json!({
                "homeCalm": home_calm,
                "homeSteps": d_home["shell"]["dashboard"]["firstRun"]["setupSteps"],
                "editSurvivedLaunch": edit_survived_launch,
                "wizardCalm": wizard_calm,
                "wizardCanContinue": setup(&d_wiz)["canContinue"],
                "setupListsEdited": setup_lists_edited,
                "editSurvivedWizard": edit_survived_wizard,
                "settingsListsEdited": settings_lists_edited,
                "editSurvivedSettings": edit_survived_settings,
            }),
        );
        sh17.quit();
        drop(srv17);
    }

    j.finish();

    #[cfg(feature = "render-capture")]
    if let Ok(mode) = std::env::var("HYPRLAYER_CAPTURE_ONBOARDING") {
        let mode = if mode == "1" { "all" } else { mode.as_str() };
        capture::run(&io, mode);
    }
}

fn stage_agy_version(sandbox: &Sandbox, version: &str) -> PathBuf {
    let real = sandbox.root.join("bin").join(if cfg!(windows) {
        "agy-real.exe"
    } else {
        "agy-real"
    });
    if !real.exists() {
        let exe = Path::new(env!("CARGO_BIN_EXE_agy_stub"));
        std::fs::hard_link(exe, &real)
            .or_else(|_| hyprlayer_core::process::copy_executable(exe, &real))
            .expect("stage agy-real");
    }
    let real_sh = real.to_string_lossy().replace('\\', "/");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"{version}\"; exit 0; fi\nexec \"{real_sh}\" \"$@\"\n"
    );
    sandbox.stage_tool("antigravity", &script)
}

fn equal_painted_lead_cards(shell: &mut Shell, d: &Value) -> bool {
    [
        "setup-lead-card:claude",
        "setup-lead-card:codex",
        "setup-lead-card:antigravity",
    ]
    .into_iter()
    .filter(|id| painted(d, id))
    .map(|id| shell.bounds_of(id).map(|b| f32::from(b.size.width)))
    .collect::<Option<Vec<f32>>>()
    .is_some_and(|ws| ws.len() >= 2 && ws.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 1.0))
}

fn prepare_lead_setup_sandbox(sandbox: &Sandbox) {
    std::fs::remove_file(sandbox.cli_config()).expect("remove CLI config");
    let standin = StandInSetupCli::stage(sandbox, "1.6.6");
    standin.write_status(
        "status",
        &["claude", "codex", "opencode", "antigravity"],
        json!([]),
    );
    set_override_in_settings(sandbox, "hyprlayer", &standin.bin);
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    sandbox.stage_tool("codex", "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
}

#[test]
fn gpui_onboarding_antigravity_lead() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_onboarding_antigravity_lead", &sandbox);

    j.step("missing Antigravity paints three equal cards with Install/Get and cannot be selected");
    {
        let s_missing = Sandbox::new();
        prepare_lead_setup_sandbox(&s_missing);
        let srv = io.handle().block_on(Server::start(&s_missing));
        let mut sh = Shell::open_fresh(&io, &s_missing);
        let (shown, d) = sh.wait(SETTLE, |d| {
            step(d) == 2
                && painted(d, "setup-lead-card:claude")
                && painted(d, "setup-lead-card:codex")
                && painted(d, "setup-lead-card:antigravity")
                && (painted(d, "setup-lead-install:antigravity")
                    || painted(d, "setup-lead-get:antigravity"))
        });
        let equal = equal_painted_lead_cards(&mut sh, &d);
        let has_action = painted(&d, "setup-lead-install:antigravity")
            || painted(&d, "setup-lead-get:antigravity");
        let not_selectable = !painted(&d, "setup-lead:antigravity");
        sh.click("setup-lead-card:antigravity");
        sh.next_frames(2);
        let d_after = sh.dump();
        j.guard(
            "Antigravity renders beside Claude and Codex with equal width and cannot be selected when missing",
            shown
                && equal
                && has_action
                && not_selectable
                && setup(&d_after)["state"]["selected"] == json!("claude"),
            json!({
                "equalWidths": equal,
                "hasInstallOrGet": has_action,
                "notSelectable": not_selectable,
                "selected": setup(&d_after)["state"]["selected"],
            }),
        );
        sh.quit();
        drop(srv);
    }

    j.step("Antigravity 1.6.4 selects, requires 1.6.7 update, disables Next, and shows Skip");
    {
        let s_old = Sandbox::new();
        prepare_lead_setup_sandbox(&s_old);
        stage_agy_version(&s_old, "1.6.4");
        let srv = io.handle().block_on(Server::start(&s_old));
        let mut sh = Shell::open_fresh(&io, &s_old);
        let (ready, _) = sh.wait(SETTLE, |d| {
            step(d) == 2 && painted(d, "setup-lead:antigravity")
        });
        sh.click("setup-lead:antigravity");
        let (selected, d) = sh.wait(SETTLE, |d| {
            setup(d)["state"]["selected"] == json!("antigravity") && painted(d, "setup-lead-update")
        });
        j.guard(
            "Antigravity 1.6.4 shows the 1.6.7 update prompt, disables Next, and offers Skip",
            ready
                && selected
                && setup(&d)["state"]["need"] == json!({ "kind": "update", "min": "1.6.7" })
                && setup(&d)["canContinue"] == json!(false)
                && setup(&d)["state"]["showSkip"] == json!(true)
                && painted(&d, "setup-skip"),
            json!({
                "selected": setup(&d)["state"]["selected"],
                "need": setup(&d)["state"]["need"],
                "canContinue": setup(&d)["canContinue"],
                "showSkip": setup(&d)["state"]["showSkip"],
                "updatePainted": painted(&d, "setup-lead-update"),
            }),
        );
        sh.quit();
        drop(srv);
    }

    j.step("Antigravity 1.6.7 cycles with Left/Right keys and saves as Lead on Next");
    prepare_lead_setup_sandbox(&sandbox);
    stage_agy_version(&sandbox, "1.6.7");
    let srv = io.handle().block_on(Server::start(&sandbox));
    let client = srv.client();
    let mut sh = Shell::open_fresh(&io, &sandbox);
    let (ready, d_ready) = sh.wait(SETTLE, |d| {
        step(d) == 2
            && setup(d)["state"]["selected"] == json!("claude")
            && painted(d, "setup-lead:antigravity")
    });
    let equal_ready = equal_painted_lead_cards(&mut sh, &d_ready);
    let mut cycle = |key: &str, want: &str| {
        sh.key(key);
        sh.wait(SETTLE, |d| setup(d)["state"]["selected"] == json!(want))
            .0
    };
    let forward = [
        cycle("right", "codex"),
        cycle("right", "antigravity"),
        cycle("right", "claude"),
    ];
    let backward = [
        cycle("left", "antigravity"),
        cycle("left", "codex"),
        cycle("left", "claude"),
    ];
    sh.click("setup-lead:antigravity");
    let (picked, d_picked) = sh.wait(SETTLE, |d| {
        setup(d)["state"]["selected"] == json!("antigravity")
            && setup(d)["canContinue"] == json!(true)
            && setup(d)["state"]["showSkip"] == json!(false)
    });
    sh.click("setup-next");
    let (at_thoughts, _) = sh.wait(SETTLE, |d| step(d) == 3);
    let saved_harness = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings")
        .agent_control
        .lead()
        .harness;
    j.guard(
        "Right and Left cycle all three cards, Next enables for Antigravity 1.6.7, and saving stores Antigravity",
        ready
            && equal_ready
            && forward.into_iter().all(|ok| ok)
            && backward.into_iter().all(|ok| ok)
            && picked
            && !painted(&d_picked, "setup-skip")
            && at_thoughts
            && saved_harness == Some(hyprlayer_core::Harness::Antigravity),
        json!({
            "equalWidths": equal_ready,
            "forward": forward,
            "backward": backward,
            "canContinue": setup(&d_picked)["canContinue"],
            "showSkip": setup(&d_picked)["state"]["showSkip"],
            "savedHarness": saved_harness.map(|h| h.as_str()),
        }),
    );

    j.step("older server without antigravity_lead hides Antigravity card and does not fake Claude");
    sh.link().hide_features(&["antigravity_lead"]);
    let mut sh = sh.reopen(&io, &sandbox);
    let (reopened, d_reopened) = sh.wait(SETTLE, |d| step(d) == 2 || step(d) == 3);
    if step(&d_reopened) == 3 {
        sh.click("setup-back");
    }
    let (on_lead, d_old) = sh.wait(SETTLE, |d| {
        step(d) == 2 && painted(d, "setup-lead-card:claude") && painted(d, "setup-lead-card:codex")
    });
    let agy_hidden = !painted(&d_old, "setup-lead-card:antigravity");
    let equal_two = equal_painted_lead_cards(&mut sh, &d_old);
    j.guard(
        "without antigravity_lead, only Claude and Codex cards paint and selected stays null",
        reopened
            && on_lead
            && agy_hidden
            && equal_two
            && setup(&d_old)["state"]["selected"].is_null(),
        json!({
            "antigravityPainted": !agy_hidden,
            "equalTwoCards": equal_two,
            "selected": setup(&d_old)["state"]["selected"],
        }),
    );
    sh.quit();
    drop(srv);
    j.finish();
}

#[test]
fn gpui_onboarding_codex_sign_in_legacy_server() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    prepare_lead_setup_sandbox(&sandbox);
    let bin = sandbox.root.join("bin");
    install_isolated_shell(&mut sandbox, &[&bin]);
    let marker = sandbox.root.join("codex-login-ran");
    let marker_sh = marker.to_string_lossy().replace('\\', "/");
    let codex_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"login\" ]; then touch \"{marker_sh}\"; exit 0; fi\necho 'codex-cli 0.180.0'\n"
    );
    sandbox.stage_tool("codex", &codex_script);
    let srv = io.handle().block_on(Server::start(&sandbox));
    let sh = Shell::open_fresh(&io, &sandbox);
    sh.link().hide_features(&["lead_codex_sign_in"]);
    sh.link().replace_text(
        r#""lead":{"harness":"claude","chosen":false,"needs":null}"#,
        r#""lead":{"harness":"codex","chosen":false,"needs":{"kind":"signIn"}}"#,
    );
    let mut sh = sh.reopen(&io, &sandbox);
    let (ready, d_ready) = sh.wait(SETTLE, |d| {
        step(d) == 2
            && setup(d)["state"]["selected"] == json!("codex")
            && painted(d, "setup-lead-sign-in")
    });
    assert!(
        ready,
        "expected Codex Lead sign-in button on legacy server, got {d_ready}"
    );
    let status_before = sh.link().said("get_setup_status");
    sh.click("setup-lead-sign-in");
    let (ran, d_after) = sh.wait(Duration::from_secs(10), |_| marker.exists());
    assert!(
        ran && sh.link().said("spawn_shell_terminal") >= 1
            && sh.link().said("spawn_lead_codex_sign_in") == 0,
        "expected plain `codex login` terminal on a server lacking lead_codex_sign_in, ran={ran}, shell_calls={}, lead_codex_calls={}, state={}",
        sh.link().said("spawn_shell_terminal"),
        sh.link().said("spawn_lead_codex_sign_in"),
        setup(&d_after)["state"]
    );
    let (settled, d_settled) = sh.wait(SETTLE, |d| {
        setup(d)["state"]["signingIn"] == json!(false)
            && !painted(d, "settings:harness:login:terminal")
    });
    let deadline = Instant::now() + SETTLE;
    while sh.link().said("get_setup_status") <= status_before && Instant::now() < deadline {
        sh.next_frames(2);
    }
    assert!(
        settled && sh.link().said("get_setup_status") > status_before,
        "expected onboarding to close the login dialog, clear signingIn, and refresh status after codex login exits 0, status_calls={} (was {status_before}), got {}",
        sh.link().said("get_setup_status"),
        setup(&d_settled)
    );
    sh.quit();
    drop(srv);
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, Entity, HeadlessAppContext, MouseButton, WindowHandle, px, size};
    use gpui_component::Root;
    use hyprlayer_client::hosts::{Host, Target};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_client::ssh::Ssh;
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::desktop::{painted, relayed_ssh};
    use hyprlayer_e2e::flows::onboard_and_import;
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};
    use hyprlayer_ui::track::Tracker;

    use super::{
        AGENTS, PM_ID, SETTLE, StandInPackageManager, StandInSetupCli, absent_path,
        set_lead_harness_in_settings, set_override_in_settings, setup, sh_path, step,
        write_ready_thoughts_config,
    };

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn save_png(image: &image::RgbaImage, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        image.save(path).expect("save screenshot png");
    }

    struct HeadlessShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
        width: f32,
        height: f32,
    }

    impl HeadlessShell {
        fn open(io: &Io, sandbox: &Sandbox, proxy_name: &str, width: f32, height: f32) -> Self {
            Self::open_hiding(io, sandbox, proxy_name, width, height, &[], None)
        }

        fn open_hiding(
            io: &Io,
            sandbox: &Sandbox,
            proxy_name: &str,
            width: f32,
            height: f32,
            hidden: &[&str],
            omarchy: Option<PathBuf>,
        ) -> Self {
            let hide = |proxy: &Proxy| proxy.hide_features(hidden);
            let sh = Self::launch(io, sandbox, proxy_name, width, height, hide, omarchy);
            sh.cx.run_until_parked();
            sh
        }

        fn launch(
            io: &Io,
            sandbox: &Sandbox,
            proxy_name: &str,
            width: f32,
            height: f32,
            link: impl FnOnce(&Proxy),
            omarchy: Option<PathBuf>,
        ) -> Self {
            let proxy_dir = sandbox.root.join(proxy_name);
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            link(&proxy);
            let dir = sandbox.root.join(format!("capture-{proxy_name}"));
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = Config {
                setup_gate: true,
                omarchy,
                ..Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile")
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(width), px(height)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
                width,
                height,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                assert!(
                    Instant::now() < deadline,
                    "capture wait timed out; last dump: {}",
                    setup(&d)
                );
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
            self.cx.run_until_parked();
        }

        fn set_theme(&mut self, mode: ThemeMode) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.set_theme(mode), cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn set_zoom(&mut self, level: u8) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.zoom = level, cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save_theme(&mut self, out: &Path, theme: &str) {
            self.save(out, &format!("theme-{theme}-train"));
            self.click("setup-back");
            self.wait(SETTLE, |d| step(d) == 2 && painted(d, "setup-next"));
            self.save(out, &format!("theme-{theme}-tracks"));
        }

        fn save_blank(&mut self, out: &Path, name: &str, (w, h): (f32, f32)) {
            use hyprlayer_desktop::appearance::TextSize;
            self.save_pair(out, &format!("{name}-{w}"));
            if h > 620.0 {
                return;
            }
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            for (size, picture) in [
                (TextSize::Larger, Some("larger-text")),
                (TextSize::Default, None),
            ] {
                self.cx
                    .update_entity(&nav, |n, cx| n.set_appearance(|a| a.text_size = size, cx));
                self.cx.run_until_parked();
                self.dump();
                if let Some(picture) = picture {
                    self.save(out, &format!("{name}-{w}-{picture}"));
                }
            }
        }

        fn pixels(&mut self) -> image::RgbaImage {
            self.cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot")
        }

        fn frames(&mut self, out: &Path, name: &str, change: impl FnOnce(&mut Self)) {
            const QUIET: Duration = Duration::from_millis(700);
            let mut last = self.pixels();
            let mut frames = 0;
            change(self);
            let mut changed = Instant::now();
            let mut clock = Instant::now();
            loop {
                self.cx.advance_clock(clock.elapsed());
                clock = Instant::now();
                let now = self.pixels();
                if now != last {
                    save_png(&now, &out.join(format!("{name}-{frames}.png")));
                    frames += 1;
                    last = now;
                    changed = Instant::now();
                }
                if !self.cx.background_executor().tick() {
                    if changed.elapsed() > QUIET {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            eprintln!("-- {name}: {frames} frame(s)");
        }

        fn page(&mut self) -> &'static str {
            let mut shown = |id: &str| self.cx.update(|cx| Tracker::find(cx, id)).is_some();
            match () {
                _ if shown("setup") => "setup",
                _ if shown("firstrun") => "first run",
                _ if shown("dashboard:greeting") => "Home",
                _ if shown("library") || shown("library-blank-page-art") => "Library",
                _ => "waiting",
            }
        }

        fn pages(
            &mut self,
            out: &Path,
            name: &str,
            started: Instant,
            (until, press): (Duration, Option<(Duration, &str)>),
        ) {
            let mut press = press;
            let mut clock = Duration::ZERO;
            let mut last = ("", image::RgbaImage::new(0, 0));
            let mut frames = 0;
            while started.elapsed() < until {
                let now = started.elapsed();
                self.cx.advance_clock(now - clock);
                clock = now;
                if let Some((_, id)) = press.take_if(|(at, _)| now >= *at) {
                    self.press(id);
                    eprintln!("-- {name}: pressed {id} at {} ms", now.as_millis());
                }
                let (page, pixels) = (self.page(), self.pixels());
                if pixels != last.1 {
                    if page != last.0 || page == "waiting" && frames < 40 {
                        let at = started.elapsed().as_millis();
                        eprintln!("-- {name}: {page} at {at} ms");
                        save_png(&pixels, &out.join(format!("{name}-{at:05}.png")));
                        frames += 1;
                    }
                    last = (page, pixels);
                }
                while self.cx.background_executor().tick() {}
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn press(&mut self, id: &str) {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
        }

        fn restyle(&mut self, change: impl FnOnce(&mut hyprlayer_desktop::appearance::Appearance)) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx
                .update_entity(&nav, |n, cx| n.set_appearance(change, cx));
        }

        fn resize(&mut self, w: f32, h: f32) {
            let _ = self.cx.update_window(self.window.into(), |_, window, _| {
                window.resize(size(px(w), px(h)))
            });
            self.cx
                .simulate_window_scale_factor_change(self.window.into(), 2.0);
        }

        fn save_scrolled_to(&mut self, out: &Path, page: &str, button: &str, name: &str) {
            use gpui::{PlatformInput, ScrollDelta, ScrollEvent};
            let find = |sh: &mut Self, id: &str| {
                sh.cx
                    .update(|cx| Tracker::find(cx, id))
                    .unwrap_or_else(|| panic!("{id} is painted"))
            };
            self.dump();
            let pane = find(self, &format!("{page}-art"));
            let wheel = PlatformInput::Scroll(ScrollEvent {
                position: pane.center(),
                delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(-4000.0))),
                ..Default::default()
            });
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_event(wheel, cx)
            });
            self.dump();
            let shown = find(self, button);
            assert!(
                pane.top() <= shown.top() && shown.bottom() <= pane.bottom(),
                "{button} at {shown:?} scrolls into {pane:?}"
            );
            self.save(out, name);
        }

        fn drag_sidebar(&mut self, by: f32) {
            use gpui::{Modifiers, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
            self.dump();
            let from = self
                .cx
                .update(|cx| Tracker::find(cx, "sidebar-resize"))
                .expect("sidebar handle")
                .center();
            let at = |x: f32| gpui::point(from.x + px(x), from.y);
            let held = |x: f32| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: at(x),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                })
            };
            for event in [
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: from,
                    click_count: 1,
                    ..Default::default()
                }),
                held(4.0),
                held(by),
                held(by),
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at(by),
                    click_count: 1,
                    ..Default::default()
                }),
            ] {
                let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_event(event, cx)
                });
                self.dump();
            }
        }

        fn assert_layout_fits(&mut self, label: &str, check_footer_vertical: bool) {
            let d = self.dump();
            let ids: Vec<String> = d["painted"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .filter(|id| id.starts_with("setup-"))
                .collect();
            let mut footer_boxes = Vec::new();
            let (w, h) = (self.width, self.height);
            for id in &ids {
                let bounds = self.cx.update(|cx| Tracker::find(cx, id));
                let Some(b) = bounds else { continue };
                let left = f32::from(b.left());
                let right = f32::from(b.right());
                let top = f32::from(b.top());
                let bottom = f32::from(b.bottom());
                assert!(
                    left >= -1.0 && right <= w + 1.0,
                    "{label}: {id} clipped horizontally ({left}..{right} in 0..{w})"
                );
                if id == "setup-exit" {
                    assert!(
                        top >= -1.0 && bottom <= h + 1.0,
                        "{label}: {id} clipped vertically ({top}..{bottom} in 0..{h})"
                    );
                }
                if matches!(
                    id.as_str(),
                    "setup-back" | "setup-next" | "setup-submit" | "setup-skip"
                ) {
                    if check_footer_vertical {
                        assert!(
                            top >= -1.0 && bottom <= h + 1.0,
                            "{label}: footer control {id} clipped vertically ({top}..{bottom} in 0..{h})"
                        );
                    }
                    footer_boxes.push((id.clone(), left, right, top, bottom));
                }
            }
            for i in 0..footer_boxes.len() {
                for j in (i + 1)..footer_boxes.len() {
                    let (ref a, al, ar, at, ab) = footer_boxes[i];
                    let (ref b, bl, br, bt, bb) = footer_boxes[j];
                    let overlap_x = al < br - 1.0 && bl < ar - 1.0;
                    let overlap_y = at < bb - 1.0 && bt < ab - 1.0;
                    assert!(
                        !(overlap_x && overlap_y),
                        "{label}: footer controls {a} and {b} overlap"
                    );
                }
            }
        }

        fn assert_equal_lead_cards(&mut self, label: &str) {
            let d = self.dump();
            let a = self
                .cx
                .update(|cx| Tracker::find(cx, "setup-lead-card:claude"))
                .expect("claude lead card bounds");
            let b = self
                .cx
                .update(|cx| Tracker::find(cx, "setup-lead-card:codex"))
                .expect("codex lead card bounds");
            let wa = f32::from(a.size.width);
            let wb = f32::from(b.size.width);
            assert!(
                (wa - wb).abs() < 1.0,
                "{label}: lead card widths differ ({wa} vs {wb})"
            );
            if painted(&d, "setup-lead-card:antigravity") {
                let c = self
                    .cx
                    .update(|cx| Tracker::find(cx, "setup-lead-card:antigravity"))
                    .expect("antigravity lead card bounds");
                let wc = f32::from(c.size.width);
                assert!(
                    (wa - wc).abs() < 1.0 && (wb - wc).abs() < 1.0,
                    "{label}: antigravity lead card width differs ({wa} vs {wb} vs {wc})"
                );
            }
        }

        fn save(&mut self, out_dir: &Path, name: &str) {
            self.cx.advance_clock(Duration::from_millis(500));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, &out_dir.join(format!("{name}.png")));
        }

        fn save_pair(&mut self, out_dir: &Path, stem: &str) {
            self.set_theme(ThemeMode::Dark);
            self.save(out_dir, &format!("{stem}-dark"));
            self.set_theme(ThemeMode::Light);
            self.save(out_dir, &format!("{stem}-light"));
            self.set_theme(ThemeMode::Dark);
        }
    }

    const BLANK_SIZES: [(f32, f32); 3] = [(1180.0, 620.0), (1440.0, 900.0), (1920.0, 1080.0)];

    fn go(sh: &mut HeadlessShell, route: hyprlayer_desktop::navigation::Route) {
        let nav = sh.cx.read_entity(&sh.desktop, |d, _| d.navigation.clone());
        sh.cx.update_entity(&nav, |n, cx| n.go(route, cx));
    }

    fn blank_setup(io: &Io, out: &Path) {
        let sb = Sandbox::new();
        std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
        sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let cli = StandInSetupCli::stage(&sb, "1.6.7");
        cli.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&sb, "hyprlayer", &cli.bin);
        set_lead_harness_in_settings(&sb, Some("claude"));
        let _srv = io.handle().block_on(Server::start(&sb));
        for (w, h) in BLANK_SIZES {
            let mut sh = HeadlessShell::open(io, &sb, &format!("b-{w}"), w, h);
            sh.wait(SETTLE, |d| {
                step(d) == 3 && setup(d)["state"]["user"] != json!("")
            });
            sh.save_blank(out, "setup-3-thoughts", (w, h));
            sh.click("setup-back");
            sh.wait(SETTLE, |d| step(d) == 2 && painted(d, "setup-next"));
            sh.save_blank(out, "setup-2-lead", (w, h));
            sh.click("setup-back");
            sh.wait(SETTLE, |d| step(d) == 1 && painted(d, "setup-next"));
            sh.save_blank(out, "setup-1-clis", (w, h));
            if h == 620.0 {
                sh.set_zoom(4);
                sh.save_pair(out, "setup-1-clis-1180-most-zoom");
                sh.set_zoom(0);
            }
            sh.click("setup-exit");
            sh.wait(SETTLE, |d| {
                d["setup"].is_null() && painted(d, "firstrun:finish-setup")
            });
            sh.save_blank(out, "home-first-run", (w, h));
            if h == 620.0 {
                sh.set_zoom(4);
                sh.save_pair(out, "home-first-run-1180-most-zoom");
                sh.save_scrolled_to(
                    out,
                    "firstrun-page",
                    "firstrun:finish-setup",
                    "home-first-run-1180-most-zoom-scrolled",
                );
            }
            drop(sh);
            let mut sh = HeadlessShell::open_hiding(
                io,
                &sb,
                &format!("bo-{w}"),
                w,
                h,
                &["setup_status"],
                None,
            );
            sh.wait(SETTLE, |d| painted(d, "setup-update-server"));
            sh.save_blank(out, "setup-0-update-server", (w, h));
        }
        for mode in [
            ThemeMode::Claude,
            ThemeMode::Cobalt,
            ThemeMode::Matrix,
            ThemeMode::Solarized,
        ] {
            let mut sh = HeadlessShell::open(io, &sb, &format!("b-{mode:?}"), 1440.0, 900.0);
            sh.wait(SETTLE, |d| step(d) == 3);
            sh.set_theme(mode);
            sh.save_theme(out, &format!("{mode:?}"));
        }
        for (i, name) in [
            "white",
            "vantablack",
            "solitude",
            "tokyo-night",
            "catppuccin-latte",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = sb.root.join(format!("omarchy-{name}"));
            std::fs::create_dir_all(dir.join("theme")).expect("stage the Omarchy dir");
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("fixtures/omarchy")
                    .join(name)
                    .join("colors.toml"),
                dir.join("theme/colors.toml"),
            )
            .expect("copy the palette");
            std::fs::write(dir.join("theme.name"), name).expect("name the theme");
            let mut sh = HeadlessShell::open_hiding(
                io,
                &sb,
                &format!("b-{i}"),
                1440.0,
                900.0,
                &[],
                Some(dir),
            );
            sh.wait(SETTLE, |d| step(d) == 3);
            sh.save_theme(out, &format!("omarchy-{name}"));
        }
    }

    fn blank_frames(io: &Io, out: &Path) {
        use hyprlayer_desktop::appearance::TextSize;
        use hyprlayer_desktop::navigation::Route;
        let sb = Sandbox::new();
        std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
        sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let cli = StandInSetupCli::stage(&sb, "1.6.7");
        cli.write_status(
            "status",
            &["claude", "codex", "opencode", "antigravity"],
            json!([]),
        );
        set_override_in_settings(&sb, "hyprlayer", &cli.bin);
        set_lead_harness_in_settings(&sb, Some("claude"));
        let srv = io.handle().block_on(Server::start(&sb));
        let mut sh = HeadlessShell::launch(io, &sb, "f", 1440.0, 900.0, |_| (), None);
        sh.frames(out, "01-launch", |_| ());
        sh.wait(SETTLE, |d| step(d) == 3);
        sh.set_theme(ThemeMode::Dark);
        for (name, id) in [
            ("02-back-to-lead", "setup-back"),
            ("03-back-to-clis", "setup-back"),
            ("04-next", "setup-next"),
            ("05-back-again", "setup-back"),
        ] {
            sh.frames(out, name, |sh| sh.press(id));
        }
        for (name, mode) in [
            ("06-dark-to-light", ThemeMode::Light),
            ("07-light-to-cobalt", ThemeMode::Cobalt),
            ("08-cobalt-to-dark", ThemeMode::Dark),
        ] {
            sh.frames(out, name, |sh| sh.restyle(|a| a.set_theme(mode)));
        }
        for (i, w) in [1430.0, 1300.0, 1180.0, 1440.0].into_iter().enumerate() {
            sh.frames(out, &format!("09-resize-{i}-{w}"), |sh| sh.resize(w, 900.0));
        }
        sh.frames(out, "10-zoom-in", |sh| sh.restyle(|a| a.zoom = 1));
        sh.frames(out, "11-zoom-out", |sh| sh.restyle(|a| a.zoom = 0));
        sh.frames(out, "12-larger-text", |sh| {
            sh.restyle(|a| a.text_size = TextSize::Larger)
        });
        sh.frames(out, "13-default-text", |sh| {
            sh.restyle(|a| a.text_size = TextSize::Default)
        });
        sh.frames(out, "14-exit-to-home", |sh| sh.press("setup-exit"));
        sh.frames(out, "15-home-to-setup", |sh| {
            sh.press("firstrun:finish-setup")
        });
        sh.frames(out, "16-exit-to-home-again", |sh| sh.press("setup-exit"));
        drop(sh);
        drop(srv);

        let sb = Sandbox::new();
        std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
        let cli = StandInSetupCli::stage(&sb, "1.6.7");
        cli.write_status("status", &["claude"], json!([]));
        set_override_in_settings(&sb, "hyprlayer", &cli.bin);
        let srv = io.handle().block_on(Server::start(&sb));
        let mut sh = HeadlessShell::launch(io, &sb, "h", 1440.0, 900.0, |_| (), None);
        sh.frames(out, "17-launch-at-clis", |_| ());
        drop(sh);
        drop(srv);

        let sb = Sandbox::new();
        sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let repo = sb.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let srv = io.handle().block_on(Server::start(&sb));
        let client = srv.client();
        let mut j = Journey::new("capture-blank-frames", &sb);
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sb, &repo));
        let mut sh = HeadlessShell::launch(io, &sb, "g", 1440.0, 900.0, |_| (), None);
        sh.frames(out, "19-launch-home", |_| ());
        sh.wait(SETTLE, |d| painted(d, "rail-library"));
        sh.set_theme(ThemeMode::Dark);
        sh.frames(out, "20-home-to-library", |sh| go(sh, Route::Library));
        sh.frames(out, "21-library-to-board", |sh| {
            go(sh, Route::project(&project))
        });
        sh.frames(out, "22-board-to-library", |sh| go(sh, Route::Library));
        sh.frames(out, "23-library-to-board-again", |sh| {
            go(sh, Route::project(&project))
        });
        sh.frames(out, "24-board-dark-to-light", |sh| {
            sh.restyle(|a| a.set_theme(ThemeMode::Light))
        });
        sh.frames(out, "25-sidebar-drag", |sh| sh.drag_sidebar(40.0));
        sh.frames(out, "26-board-resize", |sh| sh.resize(1600.0, 900.0));
    }

    fn launches(io: &Io, out: &Path) {
        const STUCK: &str = "20";
        for (name, status, press, until) in [
            ("fresh-0s", "0", None, 3),
            ("fresh-0.3s", "0.3", None, 3),
            ("fresh-1s", "1", None, 4),
            ("fresh-5s", "5", None, 13),
            ("fresh-never", STUCK, None, 14),
            ("library-at-0.9s", "2", Some(900), 7),
            ("library-at-2.5s", "2", Some(2500), 7),
        ] {
            let sb = Sandbox::new();
            std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
            sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
            let cli = StandInSetupCli::stage(&sb, "1.6.7");
            cli.write_status(
                "status",
                &["claude", "codex", "opencode", "antigravity"],
                json!([]),
            );
            std::fs::write(cli.state_dir.join("slow-status"), status).expect("slow the status");
            set_override_in_settings(&sb, "hyprlayer", &cli.bin);
            let _srv = io.handle().block_on(Server::start(&sb));
            let started = Instant::now();
            let mut sh = HeadlessShell::launch(io, &sb, "l", 1180.0, 720.0, |_| (), None);
            let press = press.map(|at| (Duration::from_millis(at), "rail-library"));
            sh.pages(out, name, started, (Duration::from_secs(until), press));
            let checks = cli
                .calls()
                .iter()
                .filter(|c| c.starts_with("ai status"))
                .count();
            eprintln!("-- {name}: {checks} status check(s)");
        }
        for (name, down) in [("existing", false), ("server-down", true)] {
            let sb = Sandbox::new();
            sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
            let repo = sb.fixture_repo("demo", &[("README.md", "# demo\n")]);
            let srv = io.handle().block_on(Server::start(&sb));
            let client = srv.client();
            let mut j = Journey::new("capture-launches", &sb);
            io.handle()
                .block_on(onboard_and_import(&mut j, &client, &sb, &repo));
            let started = Instant::now();
            let cut = |proxy: &Proxy| proxy.cut(down);
            let mut sh = HeadlessShell::launch(io, &sb, "l", 1180.0, 720.0, cut, None);
            sh.pages(out, name, started, (Duration::from_secs(5), None));
        }
    }

    fn blank_pages(io: &Io, out: &Path) {
        use hyprlayer_desktop::navigation::Route;
        let sb = Sandbox::new();
        sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
        let repo = sb.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let folder = sb.root.join("notes-folder");
        std::fs::create_dir_all(&folder).expect("create the folder project");
        let srv = io.handle().block_on(Server::start(&sb));
        let client = srv.client();
        let mut j = Journey::new("capture-blank-pages", &sb);
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sb, &repo));
        let folder = folder.display().to_string();
        let mut sh = HeadlessShell::open(io, &sb, "b-imp", 1440.0, 900.0);
        sh.wait(SETTLE, |d| painted(d, "rail-library"));
        let nav = sh.cx.read_entity(&sh.desktop, |d, _| d.navigation.clone());
        let picked = folder.clone();
        let window = sh.window;
        let _ = sh.cx.update_window(window.into(), |_, window, cx| {
            nav.update(cx, |n, cx| n.import_project(picked, window, cx))
        });
        sh.wait(SETTLE, |d| painted(d, "board-blank-new"));
        for (name, user) in [
            ("accents", "Zoë Müller-Łukasz"),
            ("cyrillic", "Екатерина"),
            ("chinese", "王小明"),
            ("long", "Maximiliana Konstantinopoulos-Featherstonehaugh"),
            ("short", "Ada"),
        ] {
            let mut config: Value =
                serde_json::from_slice(&std::fs::read(sb.cli_config()).expect("read CLI config"))
                    .expect("CLI config JSON");
            config["thoughts"]["user"] = json!(user);
            std::fs::write(
                sb.cli_config(),
                serde_json::to_vec_pretty(&config).expect("CLI config bytes"),
            )
            .expect("write CLI config");
            go(&mut sh, Route::Home);
            sh.wait(SETTLE, |d| {
                d["shell"]["dashboard"]["home"]["greeting"]
                    .as_str()
                    .is_some_and(|g| g.ends_with(user))
            });
            sh.save_pair(out, &format!("home-greeting-{name}-1440"));
            if name == "long" {
                sh.resize(1180.0, 620.0);
                sh.save_pair(out, "home-greeting-long-1180");
                sh.restyle(|a| a.text_size = hyprlayer_desktop::appearance::TextSize::Larger);
                sh.save_pair(out, "home-greeting-long-1180-larger-text");
                sh.restyle(|a| a.text_size = hyprlayer_desktop::appearance::TextSize::Default);
                sh.resize(1440.0, 900.0);
            }
        }
        drop(sh);
        for (w, h) in BLANK_SIZES {
            let mut sh = HeadlessShell::open(io, &sb, &format!("b-{w}"), w, h);
            sh.wait(SETTLE, |d| painted(d, "rail-library"));
            for (name, path) in [("worktree", &project), ("folder", &folder)] {
                go(&mut sh, Route::project(path));
                sh.wait(SETTLE, |d| {
                    d["shell"]["route"]["project"] == json!(path) && painted(d, "board-blank-new")
                });
                sh.save_blank(out, &format!("board-{name}"), (w, h));
            }
            go(&mut sh, Route::Library);
            sh.wait(SETTLE, |d| painted(d, "library-blank-new"));
            sh.save_blank(out, "library", (w, h));
            if h == 620.0 {
                sh.set_zoom(4);
                sh.save_pair(out, "library-1180-most-zoom");
                sh.set_zoom(0);
                go(&mut sh, Route::project(&project));
                sh.wait(SETTLE, |d| painted(d, "board-blank-new"));
                sh.drag_sidebar(104.0);
                sh.save_pair(out, "board-worktree-1180-narrow-pane");
                sh.set_zoom(4);
                sh.save_pair(out, "board-worktree-1180-most-zoom");
                sh.save_scrolled_to(
                    out,
                    "board-blank-page",
                    "board-blank-new",
                    "board-worktree-1180-most-zoom-scrolled",
                );
            }
        }
    }

    pub fn run(io: &Io, mode: &str) {
        if mode == "blanks" {
            let out =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/blank-screens");
            blank_setup(io, &out);
            blank_pages(io, &out);
            return;
        }
        if mode == "launches" {
            let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/launches");
            launches(io, &out);
            return;
        }
        if mode == "frames" {
            let out =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/blank-frames");
            blank_frames(io, &out);
            return;
        }
        let lead_only = mode == "lead";
        let changed_only = mode == "changed";
        let phase5_only = mode == "phase5";
        let skip_base = lead_only || changed_only || phase5_only;
        let _ = skip_base;
        let out_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/onboarding-screens");
        std::fs::create_dir_all(&out_dir).expect("create onboarding-screens dir");

        if !changed_only && !phase5_only {
            let mut sb = Sandbox::new();
            std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
            let cli = StandInSetupCli::stage(&sb, "1.6.7");
            cli.write_status("status", &[], json!([]));
            cli.write_status(
                "linked-status",
                &["claude", "codex", "opencode", "antigravity"],
                json!([]),
            );
            let real_git = sb.git.clone();
            let _pm = StandInPackageManager::stage(&mut sb, &cli.bin, &real_git);
            set_override_in_settings(&sb, "hyprlayer", &absent_path(&sb, "hyprlayer"));
            set_override_in_settings(&sb, "git", &absent_path(&sb, "git"));

            let srv = io.handle().block_on(Server::start(&sb));
            let mut sh = HeadlessShell::open(io, &sb, "cap1", 1280.0, 800.0);
            sh.wait(SETTLE, |d| {
                step(d) == 1
                    && setup(d)["state"]["loading"] == json!(false)
                    && painted(d, &format!("setup-install:{PM_ID}"))
            });
            sh.click("setup-agent:claude");
            sh.wait(SETTLE, |d| setup(d)["state"]["ticked"] == json!(["claude"]));
            if !lead_only && !changed_only {
                sh.assert_layout_fits("clis-missing-1280x800", true);
                sh.save_pair(&out_dir, "01-clis-missing");
            }

            sh.click(&format!("setup-install:{PM_ID}"));
            sh.wait(AGENTS, |d| {
                setup(d)["state"]["cli"]["state"] == json!("Ok")
                    && setup(d)["state"]["git"]["state"] == json!("Ok")
                    && setup(d)["done"]["clis"] == json!(true)
            });
            if !lead_only && !changed_only {
                sh.save_pair(&out_dir, "02-clis-installed");
            }

            sh.click("setup-next");
            sh.wait(SETTLE, |d| {
                step(d) == 2 && setup(d)["state"]["selected"] == json!("claude")
            });
            sh.assert_layout_fits("lead-1280x800", true);
            sh.assert_equal_lead_cards("11-lead-claude-ready");
            sh.save_pair(&out_dir, "11-lead-claude-ready");

            sh.click("setup-next");
            sh.wait(SETTLE, |d| {
                step(d) == 3 && setup(d)["state"]["user"] != json!("")
            });
            if !lead_only && !changed_only {
                sh.assert_layout_fits("thoughts-1280x800", true);
                sh.save_pair(&out_dir, "15-thoughts-create");

                sh.set_zoom(4);
                sh.assert_layout_fits("thoughts-max-zoom", false);
                sh.save_pair(&out_dir, "22-thoughts-max-zoom");
                sh.set_zoom(0);
            }

            {
                let mut sh_sm = HeadlessShell::open(io, &sb, "cap1-sm", 1180.0, 620.0);
                sh_sm.wait(SETTLE, |d| {
                    step(d) == 3 && setup(d)["state"]["user"] != json!("")
                });
                if !lead_only && !changed_only {
                    sh_sm.assert_layout_fits("thoughts-1180x620", true);
                    sh_sm.save_pair(&out_dir, "20-thoughts-smallest-1180x620");
                }
                sh_sm.click("setup-back");
                sh_sm.wait(SETTLE, |d| {
                    step(d) == 2 && setup(d)["state"]["selected"] == json!("claude")
                });
                sh_sm.assert_layout_fits("lead-1180x620", true);
                sh_sm.assert_equal_lead_cards("19-lead-smallest-1180x620");
                sh_sm.save_pair(&out_dir, "19-lead-smallest-1180x620");
            }

            if !lead_only && !changed_only {
                sh.click("setup-submit");
                sh.wait(SETTLE, |d| d["setup"].is_null());

                let nav = sh.cx.read_entity(&sh.desktop, |d, _| d.navigation.clone());
                sh.cx.update_entity(&nav, |n, cx| {
                    n.go(hyprlayer_desktop::navigation::Route::Settings, cx);
                });
                sh.wait(SETTLE, |d| painted(d, "settings:general:rerun-setup"));
                sh.click("settings:general:rerun-setup");
                sh.wait(SETTLE, |d| {
                    step(d) == 1 && setup(d)["canContinue"] == json!(true)
                });
                sh.click("setup-next");
                sh.wait(SETTLE, |d| step(d) == 2);
                sh.click("setup-next");
                sh.wait(SETTLE, |d| {
                    step(d) == 3 && setup(d)["state"]["configured"] == json!(true)
                });
                sh.save_pair(&out_dir, "16-thoughts-already-configured");
            }
            drop(sh);
            drop(srv);
        }

        if !lead_only && !changed_only && !phase5_only {
            {
                let mut sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                cli.write_status(
                    "linked-status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                let real_git = sb.git.clone();
                let pm = StandInPackageManager::stage(&mut sb, &cli.bin, &real_git);
                std::fs::write(&pm.git_fail_once, "1").expect("arm git fail");
                std::fs::write(&pm.codex_always_fail, "1").expect("arm codex fail");
                set_override_in_settings(&sb, "hyprlayer", &absent_path(&sb, "hyprlayer"));
                set_override_in_settings(&sb, "git", &absent_path(&sb, "git"));

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap2", 1280.0, 820.0);
                sh.wait(SETTLE, |d| {
                    step(d) == 1 && painted(d, &format!("setup-install:{PM_ID}"))
                });
                sh.click("setup-agent:codex");
                sh.wait(SETTLE, |d| setup(d)["state"]["ticked"] == json!(["codex"]));
                sh.click(&format!("setup-install:{PM_ID}"));
                sh.wait(AGENTS, |d| {
                    setup(d)["state"]["installing"] == json!(false)
                        && painted(d, "setup-install-retry")
                });
                sh.save_pair(&out_dir, "03-clis-git-failed");

                sh.click("setup-install-retry");
                sh.wait(AGENTS, |d| {
                    setup(d)["state"]["installing"] == json!(false)
                        && setup(d)["state"]["git"]["state"] == json!("Ok")
                        && setup(d)["canContinue"] == json!(true)
                });
                sh.save_pair(&out_dir, "04-clis-agent-failed");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status("status", &[], json!([]));
                std::fs::write(cli.state_dir.join("fail-link"), "1").expect("arm fail-link");
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap3", 1280.0, 820.0);
                sh.wait(AGENTS, |d| {
                    step(d) == 1
                        && setup(d)["state"]["linkError"].is_string()
                        && painted(d, "setup-link-retry")
                });
                sh.save_pair(&out_dir, "05-clis-link-failed");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let agents_dir = sb.home.join(".claude").join("agents");
                let skills_dir = sb.home.join(".claude").join("skills");
                std::fs::create_dir_all(&agents_dir).expect("agents dir");
                std::fs::create_dir_all(&skills_dir).expect("skills dir");
                let file1 = agents_dir.join("adjudicator.md");
                let file2 = skills_dir.join("create_plan");
                std::fs::write(&file1, b"user-1\n").expect("write 1");
                std::fs::write(&file2, b"user-2\n").expect("write 2");

                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                std::fs::write(cli.state_dir.join("has-conflicts"), "1").expect("mark conflicts");
                cli.write_status(
                "status",
                &["codex"],
                json!([
                    { "path": "~/.claude/agents/adjudicator.md", "kind": "file", "kept": false, "affects": ["claude"] },
                    { "path": "~/.claude/skills/create_plan", "kind": "file", "kept": false, "affects": ["claude", "opencode", "antigravity"] },
                    { "path": "~/.agents", "kind": "link", "kept": false, "affects": ["opencode", "antigravity"] }
                ]),
            );
                cli.write_status(
                    "resolved-status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap4", 1280.0, 900.0);
                sh.wait(SETTLE, |d| {
                    step(d) == 1 && painted(d, "setup-conflict-apply")
                });
                sh.save_pair(&out_dir, "06-clis-conflicts");

                {
                    let mut sh_sm = HeadlessShell::open(io, &sb, "cap4-sm", 1180.0, 620.0);
                    sh_sm.wait(SETTLE, |d| {
                        step(d) == 1
                            && setup(d)["state"]["conflicts"]
                                .as_array()
                                .is_some_and(|c| c.len() == 3)
                    });
                    sh_sm.assert_layout_fits("clis-conflicts-1180x620", false);
                    sh_sm.save_pair(&out_dir, "18-clis-smallest-1180x620");
                }
                sh.set_zoom(4);
                sh.assert_layout_fits("clis-conflicts-max-zoom", false);
                sh.save_pair(&out_dir, "21-clis-max-zoom");
                sh.set_zoom(0);

                sh.click("setup-conflict-keep:2");
                sh.wait(SETTLE, |d| {
                    setup(d)["state"]["conflicts"][2]["choice"] == json!("keep")
                });
                sh.click("setup-conflict-apply");
                sh.wait(SETTLE, |d| painted(d, "setup-show-backup"));
                sh.save_pair(&out_dir, "07-clis-conflicts-resolved");
                drop(sh);
                drop(srv);
            }
        }

        if !lead_only && !phase5_only {
            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                std::fs::write(cli.state_dir.join("fail-status"), "1").expect("arm fail-status");
                cli.write_status_with(
                "status",
                &[],
                json!([]),
                Some(json!([{ "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] }])),
            );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap5", 1280.0, 800.0);
                sh.wait(SETTLE, |d| painted(d, "setup-agents-error-retry"));
                if !changed_only && !phase5_only {
                    sh.save_pair(&out_dir, "08-clis-agents-error");
                }

                std::fs::remove_file(cli.state_dir.join("fail-status")).expect("clear fail-status");
                sh.click("setup-agents-error-retry");
                sh.wait(SETTLE, |d| painted(d, "setup-replace-edited"));
                if !changed_only && !phase5_only {
                    sh.save_pair(&out_dir, "09-clis-edited-files");
                }

                cli.write_status_with(
                    "status",
                    &[],
                    json!([]),
                    Some(json!([
                        { "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] },
                        { "path": "~/.claude/agents/adjudicator.md", "affects": ["claude"] }
                    ])),
                );
                sh.click("setup-replace-edited");
                sh.wait(SETTLE, |d| {
                    setup(d)["state"]["editedChanged"] == json!(true)
                        && setup(d)["state"]["editedPaths"]
                            .as_array()
                            .is_some_and(|p| p.len() == 2)
                });
                sh.save_pair(&out_dir, "09b-clis-edited-changed");
                drop(sh);
                drop(srv);
            }
        }

        if !lead_only && !changed_only && !phase5_only {
            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status_with("status", &[], json!([]), None);
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap6", 1280.0, 800.0);
                sh.wait(AGENTS, |d| painted(d, "setup-reinstall-anyway"));
                sh.save_pair(&out_dir, "10-clis-unchecked");
                drop(sh);
                drop(srv);
            }
        }

        if !changed_only && !phase5_only {
            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);
                sb.stage_tool("codex", "#!/bin/sh\necho 'codex-cli 0.160.0'\n");

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap7", 1280.0, 800.0);
                sh.wait(SETTLE, |d| {
                    step(d) == 2 && setup(d)["state"]["need"]["kind"] == json!("update")
                });
                sh.assert_equal_lead_cards("12-lead-codex-too-old");
                sh.save_pair(&out_dir, "12-lead-codex-too-old");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap8", 1280.0, 800.0);
                sh.wait(SETTLE, |d| {
                    step(d) == 1 && setup(d)["canContinue"] == json!(true)
                });
                sh.click("setup-next");
                sh.wait(SETTLE, |d| {
                    step(d) == 2 && setup(d)["state"]["showSkip"] == json!(true)
                });
                sh.assert_equal_lead_cards("13-lead-no-agent");
                sh.save_pair(&out_dir, "13-lead-no-agent");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                let thoughts_dir = sb.home.join("thoughts");
                std::fs::create_dir_all(&thoughts_dir).expect("create thoughts repo dir");
                let mut cli_cfg = sb.read_json(&sb.cli_config());
                cli_cfg["thoughts"] = json!({
                    "user": "e2e",
                    "backend": {
                        "kind": "git",
                        "thoughtsRepo": thoughts_dir,
                        "reposDir": "repos",
                        "globalDir": "global"
                    },
                    "repoMappings": {}
                });
                std::fs::write(
                    sb.cli_config(),
                    serde_json::to_vec_pretty(&cli_cfg).expect("encode cli config"),
                )
                .expect("write cli config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap9", 1280.0, 800.0);
                sh.wait(SETTLE, |d| painted(d, "rail-home"));
                let desktop = sh.desktop.clone();
                let _ = sh.cx.update_window(sh.window.into(), |_, window, cx| {
                    desktop.update(cx, |d, cx| {
                        d.open_setup(hyprlayer_client::setup::SetupStart::Unfinished, window, cx);
                    });
                });
                sh.wait(SETTLE, |d| {
                    step(d) == 2
                        && setup(d)["done"]["clis"] == json!(true)
                        && setup(d)["done"]["thoughts"] == json!(true)
                });
                sh.assert_equal_lead_cards("14-lead-open-hyprlayer");
                sh.save_pair(&out_dir, "14-lead-open-hyprlayer");
                drop(sh);
                drop(srv);
            }
        }

        if !lead_only && !phase5_only {
            let sb = Sandbox::new();
            std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
            let cli = StandInSetupCli::stage(&sb, "1.6.7");
            cli.write_status("status", &[], json!([]));
            set_override_in_settings(&sb, "hyprlayer", &cli.bin);

            let srv = io.handle().block_on(Server::start(&sb));
            let proxy_dir = sb.root.join("cap10");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sb.socket());
            proxy.hide_features(&["setup_status"]);
            let dir = sb.root.join("capture-cap10");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = Config {
                setup_gate: true,
                ..Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare cap10 profile")
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io_c = io.clone();
            let window = cx
                .open_window(size(px(1280.0), px(800.0)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io_c, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            let mut sh = HeadlessShell {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
                width: 1280.0,
                height: 800.0,
            };
            sh.wait(SETTLE, |d| painted(d, "setup-update-server"));
            sh.save_pair(&out_dir, "17-update-the-server");
            sh.set_theme(ThemeMode::Dark);
            sh.click("setup-update-server");
            sh.wait(SETTLE, |d| painted(d, "hosts-update-confirm"));
            sh.save(&out_dir, "17b-update-server-confirm-dark");
            sh.set_theme(ThemeMode::Light);
            sh.click("setup-update-server");
            sh.wait(SETTLE, |d| painted(d, "hosts-update-confirm"));
            sh.save(&out_dir, "17b-update-server-confirm-light");
            sh.click("hosts-update-confirm");
            sh.wait(SETTLE, |d| setup(d)["updateServer"]["error"].is_string());
            sh.save_pair(&out_dir, "17c-update-server-error");
            drop(sh);
            drop(srv);

            let sb = Sandbox::new();
            let mut cli_cfg = sb.read_json(&sb.cli_config());
            cli_cfg["thoughts"] = json!({
                "user": "e2e",
                "backend": { "kind": "notion", "parentPageId": "page-123" },
                "repoMappings": {}
            });
            std::fs::write(
                sb.cli_config(),
                serde_json::to_vec_pretty(&cli_cfg).expect("encode notion config"),
            )
            .expect("write notion config");
            sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
            let cli = StandInSetupCli::stage(&sb, "1.6.7");
            cli.write_status(
                "status",
                &["claude", "codex", "opencode", "antigravity"],
                json!([]),
            );
            set_override_in_settings(&sb, "hyprlayer", &cli.bin);
            let srv = io.handle().block_on(Server::start(&sb));
            let mut sh = HeadlessShell::open(io, &sb, "cap11", 1280.0, 800.0);
            sh.wait(SETTLE, |d| painted(d, "rail-home"));
            let desktop = sh.desktop.clone();
            let _ = sh.cx.update_window(sh.window.into(), |_, window, cx| {
                desktop.update(cx, |d, cx| {
                    d.open_setup(
                        hyprlayer_client::setup::SetupStart::At(
                            hyprlayer_client::setup::SetupStep::Thoughts,
                        ),
                        window,
                        cx,
                    );
                });
            });
            sh.wait(SETTLE, |d| {
                step(d) == 3
                    && setup(d)["state"]["configured"] == json!(true)
                    && setup(d)["state"]["probed"] == json!(true)
            });
            sh.save_pair(&out_dir, "16b-thoughts-non-git");
            drop(sh);
            drop(srv);

            let mut sb = Sandbox::new();
            std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
            sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
            let agents_dir = sb.home.join(".claude").join("agents");
            std::fs::create_dir_all(&agents_dir).expect("agents dir");
            std::fs::write(agents_dir.join("adjudicator.md"), b"user-1\n").expect("write 1");
            let cli_old = StandInSetupCli::stage(&sb, "1.6.5");
            cli_old.write_status(
                "status",
                &["codex"],
                json!([
                    { "path": "~/.claude/agents/adjudicator.md", "kind": "file", "kept": false, "affects": ["claude"] }
                ]),
            );
            let real_git = sb.git.clone();
            let _pm = StandInPackageManager::stage(&mut sb, &cli_old.bin, &real_git);
            set_override_in_settings(&sb, "hyprlayer", &cli_old.bin);
            let srv = io.handle().block_on(Server::start(&sb));
            let mut sh = HeadlessShell::open(io, &sb, "cap12", 1280.0, 800.0);
            sh.wait(SETTLE, |d| {
                step(d) == 1
                    && setup(d)["state"]["cli"]["update"]["version"] == json!("1.6.7")
                    && painted(d, &format!("setup-install:{PM_ID}"))
            });
            sh.save_pair(&out_dir, "02b-clis-update-optional");
            drop(sh);

            let proxy_dir = sb.root.join("cap12-req");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sb.socket());
            proxy.replace_text("\"required\":false", "\"required\":true ");
            let dir = sb.root.join("capture-cap12-req");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = Config {
                setup_gate: true,
                ..Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare cap12-req profile")
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io_c = io.clone();
            let window = cx
                .open_window(size(px(1280.0), px(800.0)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io_c, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            let mut sh_req = HeadlessShell {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
                width: 1280.0,
                height: 800.0,
            };
            sh_req.wait(SETTLE, |d| {
                step(d) == 1
                    && setup(d)["state"]["cli"]["update"]["required"] == json!(true)
                    && setup(d)["canContinue"] == json!(false)
            });
            sh_req.save_pair(&out_dir, "02c-clis-update-required");
            drop(sh_req);
            drop(srv);
        }

        if !lead_only && !changed_only {
            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);
                set_lead_harness_in_settings(&sb, Some("claude"));

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap11", 1280.0, 800.0);
                sh.wait(SETTLE, |d| step(d) == 3 && painted(d, "setup-exit"));
                sh.click("setup-exit");
                sh.wait(SETTLE, |d| {
                    d["setup"].is_null()
                        && d["shell"]["dashboard"]["firstRun"]["setupSteps"] == json!(["Thoughts"])
                        && painted(d, "firstrun:finish-setup")
                });
                sh.save_pair(&out_dir, "23-home-first-run-finish-setup");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                let repo = sb.fixture_repo("demo", &[("README.md", "# demo\n")]);
                let srv = io.handle().block_on(Server::start(&sb));
                let client = srv.client();
                let mut cap_j = Journey::new("capture-home-panels", &sb);
                io.handle()
                    .block_on(onboard_and_import(&mut cap_j, &client, &sb, &repo));
                drop(srv);

                set_override_in_settings(&sb, "hyprlayer", &cli.bin);
                set_override_in_settings(&sb, "git", &absent_path(&sb, "git"));
                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap12", 1280.0, 800.0);
                sh.wait(SETTLE, |d| {
                    d["setup"].is_null()
                        && d["shell"]["dashboard"]["home"]["panels"].is_object()
                        && d["shell"]["dashboard"]["home"]["setupSteps"] == json!(["CLIs"])
                        && painted(d, "dashboard:setup")
                });
                sh.save_pair(&out_dir, "24-home-panels-finish-setup");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                let _thoughts = write_ready_thoughts_config(&sb);
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                set_lead_harness_in_settings(&sb, Some("claude"));
                let agents_dir = sb.home.join(".claude").join("agents");
                let skills_dir = sb.home.join(".claude").join("skills");
                std::fs::create_dir_all(&agents_dir).expect("agents dir");
                std::fs::create_dir_all(&skills_dir).expect("skills dir");
                std::fs::write(agents_dir.join("adjudicator.md"), b"user-1\n").expect("write 1");
                std::fs::write(skills_dir.join("create_plan"), b"user-2\n").expect("write 2");

                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["codex"],
                    json!([
                        { "path": "~/.claude/agents/adjudicator.md", "kind": "file", "kept": false, "affects": ["claude"] },
                        { "path": "~/.claude/skills/create_plan", "kind": "file", "kept": false, "affects": ["claude", "opencode", "antigravity"] }
                    ]),
                );
                cli.write_status(
                    "resolved-status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([
                        { "path": "~/.claude/skills/create_plan", "kind": "file", "kept": true, "affects": ["claude", "opencode", "antigravity"] }
                    ]),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap13", 1280.0, 960.0);
                sh.wait(SETTLE, |d| d["setup"].is_null() && painted(d, "firstrun"));
                let nav = sh.cx.read_entity(&sh.desktop, |d, _| d.navigation.clone());
                sh.cx.update_entity(&nav, |n, cx| {
                    n.open_settings(
                        hyprlayer_desktop::features::settings::Section::About,
                        None,
                        cx,
                    );
                });
                sh.wait(SETTLE, |d| painted(d, "settings:general:conflict-apply"));
                sh.save_pair(&out_dir, "25-settings-conflicts");

                sh.click("settings:general:conflict-keep:1");
                sh.wait(SETTLE, |d| {
                    d["shell"]["settings"]["page"]["hyprlayer"]["conflicts"][1]["choice"]
                        == json!("keep")
                });
                sh.click("settings:general:conflict-apply");
                sh.wait(SETTLE, |d| {
                    painted(d, "settings:general:kept-replace:0")
                        && painted(d, "settings:general:show-backup")
                });
                sh.save_pair(&out_dir, "26-settings-kept-files");

                cli.write_status_with(
                    "status",
                    &[],
                    json!([]),
                    Some(
                        json!([{ "path": "~/.claude/skills/create_plan/SKILL.md", "affects": ["claude"] }]),
                    ),
                );
                sh.click("settings:general:repair");
                sh.wait(SETTLE, |d| painted(d, "settings:general:replace-edited"));
                sh.save_pair(&out_dir, "27-settings-edited-files");
                drop(sh);
                drop(srv);
            }

            {
                let sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.7");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                let remote_bin = sb.home.join("remote-bin");
                let remote_notes = sb.home.join("remote-notes");
                std::fs::create_dir_all(&remote_bin).expect("create remote-bin");
                std::fs::create_dir_all(&remote_notes).expect("create remote-notes");
                sb.write_script(
                    &remote_bin.join("git"),
                    &format!("#!/bin/sh\nexec '{}' \"$@\"\n", sh_path(&sb.git)),
                );
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);
                set_override_in_settings(&sb, "git", &absent_path(&sb, "git"));

                let srv = io.handle().block_on(Server::start(&sb));
                let ssh = relayed_ssh(&sb, env!("CARGO_BIN_EXE_relay_ssh"), "cap14", "Host *\n");
                let dir = sb.root.join("capture-cap14");
                let paths = AppPaths {
                    config: dir.join("config"),
                    data: dir.join("data"),
                    log: dir.join("logs"),
                };
                let config = Config {
                    setup_gate: true,
                    ssh: Ssh::new(ssh),
                    ..Config::new(
                        "ai.brightblock.hyprlayer.e2e".into(),
                        paths,
                        Some(Target::Remote(Host {
                            destination: "dev-server".into(),
                            label: "dev-server".into(),
                        })),
                    )
                    .expect("prepare cap14 profile")
                };
                let mut cx = HeadlessAppContext::with_platform(
                    headless_text_system(),
                    std::sync::Arc::new(hyprlayer_ui::art::Assets),
                    gpui_platform::current_headless_renderer,
                );
                cx.allow_parking();
                cx.update(shell::init);
                let mut desktop = None;
                let io_c = io.clone();
                let window = cx
                    .open_window(size(px(1280.0), px(860.0)), |window, cx| {
                        let view = cx.new(|cx| Desktop::new(config, io_c, window, cx));
                        desktop = Some(view.clone());
                        cx.new(|cx| Root::new(view, window, cx))
                    })
                    .expect("open headless window");
                cx.simulate_window_scale_factor_change(window.into(), 2.0);
                cx.run_until_parked();
                let proxy_dir = sb.root.join("cap14-unused");
                let dummy_proxy = Proxy::start(io.handle(), &proxy_dir, sb.socket());
                let mut sh = HeadlessShell {
                    cx,
                    window,
                    desktop: desktop.expect("desktop root"),
                    _proxy: dummy_proxy,
                    width: 1280.0,
                    height: 860.0,
                };
                sh.wait(SETTLE, |d| {
                    step(d) == 1
                        && setup(d)["remote"] == json!(true)
                        && painted(d, "setup-locate:git")
                });
                sh.click("setup-locate:git");
                sh.wait(SETTLE, |d| {
                    painted(d, "browse") && painted(d, "browse:remote-bin")
                });
                sh.click("browse:remote-bin");
                sh.wait(SETTLE, |d| painted(d, "browse:git"));
                sh.click("browse:git");
                sh.save_pair(&out_dir, "28-remote-clis-locate-browser");

                sh.click("browse-choose");
                sh.wait(SETTLE, |d| {
                    !painted(d, "browse") && setup(d)["canContinue"] == json!(true)
                });
                sh.click("setup-next");
                sh.wait(SETTLE, |d| {
                    step(d) == 2 && setup(d)["canContinue"] == json!(true)
                });
                sh.click("setup-next");
                sh.wait(SETTLE, |d| step(d) == 3 && painted(d, "setup-browse"));
                sh.click("setup-browse");
                sh.wait(SETTLE, |d| {
                    painted(d, "browse") && painted(d, "browse:remote-notes")
                });
                sh.save_pair(&out_dir, "29-remote-thoughts-folder-browser");
                drop(sh);
                drop(srv);
            }

            {
                let mut sb = Sandbox::new();
                std::fs::remove_file(sb.cli_config()).expect("remove CLI config");
                sb.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
                let cli = StandInSetupCli::stage(&sb, "1.6.5");
                cli.write_status(
                    "status",
                    &["claude", "codex", "opencode", "antigravity"],
                    json!([]),
                );
                std::fs::write(cli.state_dir.join("noop-update"), "1").expect("arm noop-update");
                let real_git = sb.git.clone();
                let _pm = StandInPackageManager::stage(&mut sb, &cli.bin, &real_git);
                set_override_in_settings(&sb, "hyprlayer", &cli.bin);

                let srv = io.handle().block_on(Server::start(&sb));
                let mut sh = HeadlessShell::open(io, &sb, "cap15", 1280.0, 860.0);
                sh.wait(SETTLE, |d| step(d) == 2 && painted(d, "setup-back"));
                sh.click("setup-back");
                sh.wait(SETTLE, |d| {
                    step(d) == 1 && painted(d, &format!("setup-install:{PM_ID}"))
                });
                sh.click(&format!("setup-install:{PM_ID}"));
                sh.wait(AGENTS, |d| {
                    setup(d)["state"]["installing"] == json!(false)
                        && painted(d, "setup-install-retry")
                });
                sh.save_pair(&out_dir, "30-cli-update-still-old");
                drop(sh);
                drop(srv);
            }
        }
    }
}
