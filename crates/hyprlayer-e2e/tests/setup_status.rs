use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::cli_auto_update::{
    CliAutoUpdateOutcome, CliAutoUpdateSkip, CliInstallOrigin,
};
use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_e2e::symlinks::symlink;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;

const UPDATE: Duration = Duration::from_secs(30);
const BEFORE_SETUP: &str = "1.6.5";
const WITH_SETUP: &str = "1.6.6";
const RELEASE_CANDIDATE: &str = "1.6.6-rc.1";
const RECOMMENDED: &str = "1.6.7";
const RECOMMENDED_RC: &str = "1.6.7-rc.1";
const HARNESSES: [&str; 4] = ["claude", "codex", "opencode", "antigravity"];

struct StandInCli {
    dir: PathBuf,
    run: PathBuf,
    home: PathBuf,
    store: PathBuf,
}

impl StandInCli {
    fn stage(sandbox: &Sandbox, version: &str) -> Self {
        let dir = sandbox.root.join(format!("cli-{version}"));
        std::fs::create_dir_all(&dir).expect("create the CLI's dir");
        let own = |name: &str| dir.join(name).display().to_string();
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'hyprlayer {version}'; exit 0; }}\n\
             for arg in \"$@\"; do echo \"$arg\" >> '{log}'; done\n\
             echo \"$1 $2: ${{HYPRLAYER_SKIP_AGENT_CHECK:-unset}}\" >> '{checks}'\ncase \"$1 $2\" in\n\
             \"ai status\") case \"$*\" in *--read-only*) ;; *) [ -f '{installs}' ] && {{ echo one >> '{runs}'; [ -d '{half}' ] && {{ cp -R '{half}'/. '{home}'; mv '{started}' '{status}'; sleep 2; cp -R '{rest}'/. '{home}'; }}; mv '{installs}' '{status}'; }} ;; esac; cat '{status}' ;;\n\
             \"ai resolve\") [ -f '{resolve}' ] && cat '{resolve}' || {{ cat '{refusal}' >&2; exit 1; }} ;;\n\
             \"ai reinstall\") [ -f '{reinstall}' ] && {{ echo 'Saved 2 edited agent files' >&2; exit 0; }}\n\
             echo 'files are in the way' >&2; exit 1 ;;\n\"self-update \") touch '{updating}'; while [ -f '{updating}' ]; do sleep 0.1; done ;;\n*) echo 'not in this stand-in' >&2; exit 1 ;;\nesac\n",
            log = own("ran"),
            checks = own("checks"),
            status = own("status.json"),
            resolve = own("resolve.json"),
            reinstall = own("reinstall.json"),
            refusal = own("refusal"),
            installs = own("installs.json"),
            started = own("started.json"),
            runs = own("install-runs"),
            half = own("half"),
            rest = own("rest"),
            home = sandbox.home.display(),
            updating = own("updating"),
        );
        let run = sandbox.write_script(&dir.join("hyprlayer"), &script);
        Self {
            dir,
            run,
            home: sandbox.home.clone(),
            store: sandbox.cli_config().with_file_name("agents"),
        }
    }

    fn answers(&self, call: &str, with: Value) {
        std::fs::write(self.dir.join(format!("{call}.json")), with.to_string())
            .expect("write what the CLI answers");
    }

    fn status(&self, version: &str, claude: bool, codex: bool) -> Value {
        let platform = |id: &str, name: &str, installed: bool| json!({ "id": id, "name": name, "installed": installed, "location": self.home.join(format!(".{id}")) });
        json!({
            "agentTool": "Claude + Codex",
            "installed": claude && codex,
            "location": self.store,
            "platforms": [
                platform("claude", "Claude Code", claude),
                platform("codex", "Codex", codex),
            ],
            "assetsVersion": version,
            "pinnedVersion": null,
            "desiredVersion": version,
            "binaryVersion": version,
            "agentsInstalledSha": null,
            "lastAgentCheck": null,
        })
    }

    fn links(&self, linked: &[&str], conflicts: Value) {
        let names = ["Claude Code", "Codex", "OpenCode", "Antigravity"];
        let providers: Vec<Value> = HARNESSES
            .iter()
            .zip(names)
            .map(|(id, name)| json!({ "id": id, "name": name, "linked": linked.contains(id) }))
            .collect();
        let mut status = self.status(
            WITH_SETUP,
            linked.contains(&"claude"),
            linked.contains(&"codex"),
        );
        status["providers"] = json!(providers);
        status["conflicts"] = conflicts;
        status["edited"] = json!([]);
        self.answers("status", status);
    }

    fn take_args(&self) -> Vec<String> {
        let log = self.dir.join("ran");
        let args = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(log);
        args.lines().map(str::to_string).collect()
    }
}

async fn pin(j: &mut Journey, client: &Arc<RpcClient>, kind: BinaryKind, path: &Path) {
    let path = Some(path.display().to_string());
    j.call(client, Request::SetBinaryOverride { kind, path })
        .await
        .expect("set_binary_override");
}

async fn setup(j: &mut Journey, client: &Arc<RpcClient>) -> Value {
    let status = j
        .call(client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let agents = status["agents"].as_array().cloned().unwrap_or_default();
    let agents: serde_json::Map<String, Value> = agents
        .iter()
        .map(|agent| {
            let shown = json!({
                "tool": text(agent, "/binary/state/state"),
                "linked": agent["linked"],
                "conflicts": agent["conflicts"],
            });
            (text(agent, "/harness"), shown)
        })
        .collect();
    json!({
        "cli": text(&status, "/cli/binary/state/state"),
        "git": text(&status, "/git/binary/state/state"),
        "agents": agents,
        "lead": status["lead"],
        "thoughts": status["thoughts"],
        "hasProjects": status["hasProjects"],
    })
}

async fn choose_lead(j: &mut Journey, client: &Arc<RpcClient>, bootstrap: &Value, lead: Value) {
    let mut settings = bootstrap["settings"].clone();
    settings["agentControl"]["lead"]["harness"] = lead;
    let settings = serde_json::from_value(settings).expect("settings");
    j.call(client, Request::SetAppSettings { settings })
        .await
        .expect("set_app_settings");
}

fn all(tool: &str, linked: bool) -> Value {
    let agent = json!({ "tool": tool, "linked": linked, "conflicts": [] });
    HARNESSES
        .iter()
        .map(|id| (id.to_string(), agent.clone()))
        .collect()
}

fn lead(harness: Option<&str>, chosen: bool, needs: Value) -> Value {
    json!({ "harness": harness, "chosen": chosen, "needs": needs })
}

fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<(PathBuf, Vec<u8>)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|entry| match entry.path() {
            path if path.is_dir() => {
                let mut inside = files_under(&path);
                inside.push((path, Vec::new()));
                inside
            }
            path => vec![(path.clone(), std::fs::read(&path).unwrap_or_default())],
        })
        .collect();
    files.sort();
    files
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_status() {
    let sandbox = Sandbox::new();
    let absent = sandbox.root.join("absent");
    let config_dir = sandbox
        .cli_config()
        .parent()
        .expect("its dir")
        .to_path_buf();
    std::fs::remove_dir_all(&config_dir).expect("start with no CLI config");
    sandbox.pin_cli(&absent.join("hyprlayer"));
    let mut j = Journey::new("setup_status", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    pin(&mut j, &client, BinaryKind::Git, &absent.join("git")).await;

    j.step("nothing is installed");
    let folders = || (files_under(&sandbox.home), files_under(&sandbox.app_config));
    let before = folders();
    let got = setup(&mut j, &client).await;
    j.guard(
        "every part is missing",
        got == json!({
            "cli": "missing",
            "git": "missing",
            "agents": all("missing", false),
            "lead": lead(None, false, Value::Null),
            "thoughts": { "state": "missing" },
            "hasProjects": false,
        }) && client.server_features().setup_status,
        got,
    );

    j.step("the CLI and Git are installed, and nothing is set up");
    pin(&mut j, &client, BinaryKind::Git, &sandbox.git).await;
    pin(&mut j, &client, BinaryKind::Hyprlayer, &sandbox.hyprlayer).await;
    let pinned = files_under(&sandbox.app_config);
    let got = setup(&mut j, &client).await;
    j.guard(
        "both are found and nothing else is",
        got["cli"] == "ok" && got["git"] == "ok" && got["agents"] == all("missing", false),
        got,
    );
    let old = StandInCli::stage(&sandbox, BEFORE_SETUP);
    pin(&mut j, &client, BinaryKind::Hyprlayer, &old.run).await;
    setup(&mut j, &client).await;
    let asked = old.take_args();
    j.guard(
        "a CLI that would install the agent files isn't asked about them",
        asked.is_empty(),
        json!({ "asked": asked }),
    );
    let home_kept = files_under(&sandbox.home) == before.0;
    j.guard(
        "reading the status left the home and config folders as they were",
        home_kept && !config_dir.exists() && pinned.len() == before.1.len(),
        json!({ "home_unchanged": home_kept, "cli_config_made": config_dir.exists() }),
    );

    j.step("check a folder for thoughts");
    let thoughts = sandbox.home.join("thoughts");
    let fine = j
        .call(
            &client,
            Request::CheckThoughtsLocation {
                path: thoughts.display().to_string(),
            },
        )
        .await
        .expect("check_thoughts_location");
    let relative = j
        .call(
            &client,
            Request::CheckThoughtsLocation {
                path: "thoughts".into(),
            },
        )
        .await
        .err()
        .map(|e| e.code);
    j.guard(
        "a new folder here is fine and isn't made, and one that isn't a full path is refused",
        fine.is_null() && !thoughts.exists() && relative.as_deref() == Some("invalid_path"),
        json!({ "problem": fine, "made": thoughts.exists(), "relative": relative }),
    );

    j.step("thoughts are set up, with the CLI from before setup");
    j.call(
        &client,
        Request::InitThoughtsRepo {
            user: "e2e".into(),
            source: ThoughtsSource::Create {
                path: thoughts.display().to_string(),
            },
        },
    )
    .await
    .expect("init_thoughts_repo");
    old.answers("status", old.status(BEFORE_SETUP, true, true));
    let got = setup(&mut j, &client).await;
    let asked = old.take_args();
    j.guard(
        "thoughts is ready and a pre-1.6.6 CLI still isn't asked about agent files",
        got["agents"] == all("missing", false)
            && got["thoughts"]["state"] == "ready"
            && asked.is_empty(),
        json!({ "agents": got["agents"], "thoughts": got["thoughts"], "asked": asked }),
    );

    j.step("the CLI is upgraded in a terminal, where it was");
    let script = sandbox
        .read(&old.run.with_extension(""))
        .expect("the CLI's script");
    let upgraded = script.replace(
        &format!("echo 'hyprlayer {BEFORE_SETUP}'"),
        &format!("echo 'hyprlayer {WITH_SETUP}'"),
    );
    sandbox.restage_script(&old.run, &upgraded);
    let status = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let version = text(&status, "/cli/binary/version");
    j.guard(
        "the next status has the new version, with no restart",
        version == WITH_SETUP,
        json!({ "version": version }),
    );

    j.step("the agents are installed one by one");
    let cli = StandInCli::stage(&sandbox, WITH_SETUP);
    cli.links(&HARNESSES, json!([]));
    pin(&mut j, &client, BinaryKind::Hyprlayer, &cli.run).await;
    let got = setup(&mut j, &client).await;
    j.guard(
        "with no agent there is no Lead to pick, and the CLI is asked read-only",
        got["lead"] == lead(None, false, Value::Null)
            && cli.take_args() == ["ai", "status", "--json", "--read-only"],
        json!({ "lead": got["lead"] }),
    );
    let codex = sandbox.install_absent("codex", "#!/bin/sh\necho 'codex-cli 0.160.0'\n");
    let got = setup(&mut j, &client).await;
    j.guard(
        "a Codex too old to lead isn't picked, though chats can use it",
        got["agents"]["codex"]["tool"] == "ok" && got["lead"] == lead(None, false, Value::Null),
        json!({ "codex": got["agents"]["codex"], "lead": got["lead"] }),
    );
    sandbox.restage_script(&codex, "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
    let got = setup(&mut j, &client).await;
    j.guard(
        "a newer one is",
        got["lead"] == lead(Some("codex"), false, Value::Null),
        json!({ "lead": got["lead"] }),
    );
    let claude = sandbox.install_absent("claude", "#!/bin/sh\necho '2.1.294 (Claude Code)'\n");
    let got = setup(&mut j, &client).await;
    j.guard(
        "a Claude Code too old to lead isn't picked, though chats can use it",
        got["agents"]["claude"]["tool"] == "ok"
            && got["lead"] == lead(Some("codex"), false, Value::Null),
        json!({ "claude": got["agents"]["claude"], "lead": got["lead"] }),
    );
    sandbox.restage_script(&claude, "#!/bin/sh\necho '2.1.322 (Claude Code)'\n");
    sandbox.install_absent("antigravity", "#!/bin/sh\necho 1.7.0\n");
    sandbox.install_absent("opencode", "#!/bin/sh\necho 2.4.0\n");
    let got = setup(&mut j, &client).await;
    j.guard(
        "with everything installed Claude is the default, still for the person to confirm",
        got == json!({
            "cli": "ok",
            "git": "ok",
            "agents": all("ok", true),
            "lead": lead(Some("claude"), false, Value::Null),
            "thoughts": { "state": "ready", "backendKind": "git", "path": thoughts },
            "hasProjects": false,
        }),
        got,
    );

    j.step("the CLI is a release candidate of that version");
    let candidate = StandInCli::stage(&sandbox, RELEASE_CANDIDATE);
    candidate.links(&HARNESSES, json!([]));
    pin(&mut j, &client, BinaryKind::Hyprlayer, &candidate.run).await;
    setup(&mut j, &client).await;
    let args = candidate.take_args();
    j.guard(
        "it is asked as the release is",
        args == ["ai", "status", "--json", "--read-only"],
        json!({ "args": args }),
    );
    pin(&mut j, &client, BinaryKind::Hyprlayer, &cli.run).await;

    j.step("the person has files of their own where two agents' files go");
    let settled = json!({
        "path": sandbox.home.join(".claude").join("agents").join("herald.md"),
        "provider": "claude",
        "affects": ["claude"],
        "kind": "file",
        "kept": true,
    });
    let open = json!({
        "path": sandbox.home.join(".agents").join("skills").join("commit"),
        "provider": "codex",
        "affects": ["codex", "opencode", "antigravity"],
        "kind": "folder",
        "kept": false,
    });
    cli.links(&["claude"], json!([open, settled]));
    let got = setup(&mut j, &client).await;
    let of = |id: &str| got["agents"][id]["conflicts"][0]["path"].clone();
    j.guard(
        "each agent that reads the folder shows the conflict, and a kept file leaves its agent linked",
        got["agents"]["claude"]["linked"] == true
            && of("claude") == settled["path"]
            && ["codex", "opencode", "antigravity"]
                .iter()
                .all(|id| of(id) == open["path"] && got["agents"][id]["linked"] == false),
        got["agents"].clone(),
    );
    cli.links(&HARNESSES, json!([]));

    j.step("the person chose a Codex Lead, and it goes away");
    let bootstrap = j
        .call(&client, Request::GetBootstrap {})
        .await
        .expect("get_bootstrap");
    choose_lead(&mut j, &client, &bootstrap, json!("codex")).await;
    let ready = setup(&mut j, &client).await["lead"].clone();
    sandbox.restage_script(&codex, "#!/bin/sh\necho 'codex-cli 0.160.0'\n");
    let old_codex = setup(&mut j, &client).await["lead"].clone();
    std::fs::remove_file(&codex).expect("uninstall codex");
    let gone = setup(&mut j, &client).await["lead"].clone();
    let update = json!({ "kind": "update", "min": "0.174.0" });
    j.guard(
        "it stays their choice, and the status says what it needs",
        ready == lead(Some("codex"), true, Value::Null)
            && old_codex == lead(Some("codex"), true, update)
            && gone == lead(Some("codex"), true, json!({ "kind": "install" })),
        json!({ "ready": ready, "too_old": old_codex, "gone": gone }),
    );

    j.step("someone who has a project never chose a Lead");
    choose_lead(&mut j, &client, &bootstrap, Value::Null).await;
    let folder = sandbox.home.join("notes");
    std::fs::create_dir_all(&folder).expect("create a folder to add");
    j.call(
        &client,
        Request::ImportLocalFolder {
            path: folder.display().to_string(),
            directory_name: None,
        },
    )
    .await
    .expect("import_local_folder");
    let got = setup(&mut j, &client).await;
    j.guard(
        "they aren't asked: their Lead is Claude, as it is today",
        got["hasProjects"] == true && got["lead"] == lead(Some("claude"), true, Value::Null),
        json!({ "hasProjects": got["hasProjects"], "lead": got["lead"] }),
    );
    sandbox.restage_script(&claude, "#!/bin/sh\necho '2.1.294 (Claude Code)'\n");
    let got = setup(&mut j, &client).await;
    let update = json!({ "kind": "update", "min": "2.1.295" });
    j.guard(
        "with a Claude Code too old to lead, the status says which one it needs",
        got["lead"] == lead(Some("claude"), true, update),
        json!({ "lead": got["lead"] }),
    );

    j.step("the thoughts folder, then the config, can't be read");
    let config = sandbox
        .read(&sandbox.cli_config())
        .expect("the CLI's config");
    let [here, gone] =
        [thoughts, sandbox.home.join("gone")].map(|folder| json!(folder).to_string());
    assert!(config.contains(&here), "the config names the folder");
    std::fs::write(sandbox.cli_config(), config.replace(&here, &gone))
        .expect("name a folder that is gone");
    let gone = setup(&mut j, &client).await["thoughts"].clone();
    std::fs::write(sandbox.cli_config(), "{ not json").expect("break the CLI config");
    let broken = setup(&mut j, &client).await["thoughts"]["state"].clone();
    j.guard(
        "each says so instead of passing for not set up",
        gone["state"] == "unreachable"
            && gone["why"] == json!({ "kind": "notFound" })
            && broken == "configError",
        json!({ "gone": gone, "broken": broken }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_conflicts() {
    let sandbox = Sandbox::new();
    let agents = sandbox.home.join(".claude").join("agents");
    let skill = sandbox.home.join(".claude").join("skills").join("commit");
    let shared = sandbox.home.join(".agents").join("skills").join("commit");
    let own = agents.join("adjudicator.md");
    let same = agents.join("herald.md");
    let old = StandInCli::stage(&sandbox, BEFORE_SETUP);
    old.answers("status", old.status(BEFORE_SETUP, false, false));
    let bundle = old.store.join(BEFORE_SETUP).join("claude");
    let our_skill = bundle.join("skills").join("commit");
    for dir in [&agents, &skill, &shared, &bundle.join("agents"), &our_skill] {
        std::fs::create_dir_all(dir).expect("create a dir");
    }
    for name in ["adjudicator.md", "herald.md", "scout.md"] {
        std::fs::write(bundle.join("agents").join(name), "Ours.\n").expect("write our agent");
    }
    std::fs::hard_link(
        bundle.join("agents").join("scout.md"),
        agents.join("scout.md"),
    )
    .expect("link one of ours");
    std::fs::write(&own, "My own adjudicator.\n").expect("write the person's agent");
    std::fs::write(&same, "Ours.\n").expect("copy one of ours");
    std::fs::write(agents.join("mine.md"), "Mine.\n").expect("write an agent we don't have");
    for dir in [&skill, &shared] {
        std::fs::write(dir.join("SKILL.md"), "My own skill.\n").expect("write the person's skill");
    }
    sandbox.pin_cli(&old.run);
    let ours = old.store.join(BEFORE_SETUP).join("codex").join("agents");
    std::fs::create_dir_all(&ours).expect("create our Codex agents");
    std::fs::create_dir_all(sandbox.home.join(".codex")).expect("create .codex");
    symlink(&ours, sandbox.home.join(".codex").join("agents")).expect("link the whole folder");
    let theirs = || [".claude", ".agents"].map(|folder| files_under(&sandbox.home.join(folder)));
    let before = theirs();
    let mut j = Journey::new("agent_conflicts", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("repair with the CLI from before setup");
    let repaired = repair(&mut j, &client).await;
    j.guard(
        "it says what is in the way in every folder the CLI fills",
        repaired["ok"] == false
            && names(&repaired)
                == [
                    ".agents/skills/commit: folder",
                    ".claude/agents/adjudicator.md: file",
                    ".claude/agents/herald.md: file",
                    ".claude/skills/commit: folder",
                ],
        json!({ "ok": repaired["ok"], "conflicts": names(&repaired) }),
    );
    j.guard(
        "it moves and deletes nothing",
        theirs() == before,
        json!({ "unchanged": theirs() == before }),
    );
    let refused = resolve(&mut j, &client, &[&own], &[], true).await;
    old.take_args();
    j.guard(
        "settling them needs a newer CLI",
        refused == json!("binary_too_old"),
        json!({ "error": refused }),
    );

    j.step("repair with the CLI that settles conflicts");
    let cli = StandInCli::stage(&sandbox, WITH_SETUP);
    pin(&mut j, &client, BinaryKind::Hyprlayer, &cli.run).await;
    let entry = |path: &Path, kept: bool| json!({ "path": path, "provider": "claude", "affects": ["claude"], "kind": "file", "kept": kept });
    cli.links(&[], json!([entry(&own, false), entry(&same, true)]));
    let repaired = repair(&mut j, &client).await;
    j.guard(
        "it lists the ones still open, and changes nothing",
        names(&repaired) == [".claude/agents/adjudicator.md: file"] && theirs() == before,
        json!({ "conflicts": names(&repaired), "unchanged": theirs() == before }),
    );

    j.step("the person replaces one and keeps one");
    let backup = sandbox.home.join("backup").join("adjudicator.md");
    cli.answers(
        "resolve",
        json!({
            "replaced": [{ "path": own, "backup": backup }],
            "kept": [same],
            "installed": true,
            "conflicts": [entry(&same, true)],
        }),
    );
    cli.take_args();
    let settled = resolve(&mut j, &client, &[&own], &[&same], true).await;
    let args = cli.take_args();
    let spelled = |path: &Path| path.display().to_string();
    let asked = [
        "ai",
        "resolve",
        "--json",
        "--replace",
        &spelled(&own),
        "--keep",
        &spelled(&same),
    ]
    .map(str::to_string);
    j.guard(
        "the CLI gets both paths as they were listed, and the answer names the backup",
        args.ends_with(&asked)
            && settled["replaced"][0]["backup"] == json!(backup)
            && settled["installed"] == true,
        json!({ "asked_as_listed": args.ends_with(&asked), "answer": settled }),
    );
    resolve(&mut j, &client, &[&own], &[], false).await;
    let args = cli.take_args();
    j.guard(
        "a backup is made unless the person turns it off",
        !asked.contains(&"--no-backup".into()) && args.last().is_some_and(|a| a == "--no-backup"),
        json!({ "last": args.last() }),
    );

    j.step("the CLI refuses a choice");
    std::fs::remove_file(cli.dir.join("resolve.json")).expect("make the CLI refuse");
    std::fs::write(cli.dir.join("refusal"), "not a conflict\n").expect("write why");
    let refused = resolve(&mut j, &client, &[&own], &[], true).await;
    j.guard(
        "its error reaches the person",
        refused == json!("exec_failed") && theirs() == before,
        json!({ "error": refused, "unchanged": theirs() == before }),
    );
    let reinstall_first = "Error: Version 1.6.6 of the agent files is missing, edited or unreadable, so conflicts can't be listed. Run 'hyprlayer ai reinstall' first. It backs up your edits.\n";
    std::fs::write(cli.dir.join("refusal"), reinstall_first).expect("write why");
    let refused = resolve(&mut j, &client, &[&own], &[], true).await;
    j.guard(
        "agent files that need a reinstall first have an error of their own",
        refused == json!("agent_files_need_reinstall") && theirs() == before,
        json!({ "error": refused, "unchanged": theirs() == before }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edited_agents() {
    let sandbox = Sandbox::new();
    let cli = StandInCli::stage(&sandbox, WITH_SETUP);
    let herald = sandbox
        .home
        .join(".claude")
        .join("agents")
        .join("herald.md");
    let herald = herald.display().to_string();
    let skill = sandbox.home.join(".agents").join("skills").join("commit");
    let added = skill.join("notes.md").display().to_string();
    let shared = ["codex", "opencode", "antigravity"];
    cli.links(&shared, json!([]));
    let mut status = sandbox.read_json(&cli.dir.join("status.json"));
    let mut without_the_key = status.clone();
    without_the_key
        .as_object_mut()
        .expect("a status")
        .remove("edited");
    status["edited"] = json!([
        { "path": herald, "affects": ["claude"] },
        { "path": added, "affects": shared },
    ]);
    cli.answers("status", status);
    sandbox.pin_cli(&cli.run);
    let mut j = Journey::new("edited_agents", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("one agent file was edited, and one added to a shared skill");
    let status = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let agents: serde_json::Map<String, Value> = status["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|agent| {
            let shown = json!({ "linked": agent["linked"], "edited": agent["edited"] });
            (text(agent, "/harness"), shown)
        })
        .collect();
    j.guard(
        "each agent lists the files it reads, linked or not",
        agents["claude"] == json!({ "linked": false, "edited": [herald] })
            && shared
                .iter()
                .all(|id| agents[*id] == json!({ "linked": true, "edited": [added] })),
        json!(agents),
    );

    j.step("the app reads the agents' status everywhere it shows it");
    cli.take_args();
    for request in [
        Request::GetAiStatus {},
        Request::AgentBundleStatus {},
        Request::AgentHarnessCounts {},
    ] {
        j.call(&client, request).await.expect("read the status");
    }
    let read_only = ["ai", "status", "--json", "--read-only"];
    let args = cli.take_args();
    j.guard(
        "no read lets the CLI replace an edit",
        args == read_only.repeat(3),
        json!({ "args": args }),
    );

    j.step("everything that would replace the edits is refused");
    let refused = [
        ("update", Request::UpdateAgentBundle {}),
        ("repair", Request::RepairAgentBundle {}),
        (
            "another version",
            Request::InstallAgentBundleVersion { version: None },
        ),
        (
            "settling a conflict",
            Request::ResolveAgentConflicts {
                replace: vec![],
                keep: vec![],
                backup: true,
            },
        ),
        ("reinstalling anyway", Request::ReinstallAgentsAnyway {}),
        (
            "replacing them with only one named",
            Request::ReplaceEditedAgents {
                seen: vec![herald.clone()],
            },
        ),
    ];
    for (what, request) in refused {
        let error = j.call(&client, request).await.err();
        let told = error.as_ref().is_some_and(|e| e.message.contains(&added));
        let args = cli.take_args();
        j.guard(
            &format!("{what}: the error names the files, and the CLI only reads"),
            error
                .as_ref()
                .is_some_and(|e| e.code == "agent_files_edited")
                && told
                && args == read_only,
            json!({ "error": error.map(|e| e.code), "names_them": told, "args": args }),
        );
    }

    j.step("the person saw both and says to replace them");
    cli.answers("reinstall", json!({}));
    let replaced = j
        .call(
            &client,
            Request::ReplaceEditedAgents {
                seen: vec![herald, added],
            },
        )
        .await
        .expect("replace_edited_agents");
    let args = cli.take_args();
    j.guard(
        "the CLI is asked to, and what it says about the saved copies comes back",
        replaced["ok"] == true
            && args[read_only.len()..] == ["ai", "reinstall", "--force"]
            && text(&replaced, "/stderr").contains("Saved 2"),
        json!({ "ok": replaced["ok"], "args": args, "stderr": replaced["stderr"] }),
    );

    j.step("the server's other calls leave agent files to the calls that are about them");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let import = Request::ImportProject {
        path: repo.display().to_string(),
        branch: None,
        directory_name: None,
        thoughts_dir: None,
        profile: None,
        bootstrap_user: None,
    };
    let _ = j.call(&client, import).await;
    let log = sandbox.read(&cli.dir.join("checks")).unwrap_or_default();
    let checks: BTreeSet<&str> = log.lines().collect();
    let expected = [
        "ai reinstall: unset",
        "ai status: unset",
        "thoughts init: 1",
    ];
    j.guard(
        "only they let the CLI check them",
        checks.iter().eq(expected.iter()),
        json!({ "skips_the_check": checks }),
    );

    j.step("a CLI that doesn't report edits");
    cli.answers("status", without_the_key);
    let status = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let edited: Vec<Value> = status["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|agent| agent["edited"].clone())
        .collect();
    j.guard(
        "the status says unknown, not none",
        edited == vec![Value::Null; HARNESSES.len()],
        json!({ "edited": edited }),
    );

    j.step("the CLI can't say whether files were edited");
    let banner = "a shell shim prints this first";
    let answers = [
        (
            "it leaves the list out",
            sandbox.read(&cli.dir.join("status.json")),
        ),
        ("its answer isn't readable", Some(banner.to_string())),
    ];
    for (how, answer) in answers {
        let answer = answer.expect("the CLI's answer");
        std::fs::write(cli.dir.join("status.json"), answer).expect("write the CLI's answer");
        cli.take_args();
        let mut codes = Vec::new();
        for request in [
            Request::UpdateAgentBundle {},
            Request::RepairAgentBundle {},
            Request::InstallAgentBundleVersion { version: None },
            Request::ReplaceEditedAgents { seen: vec![] },
            Request::ResolveAgentConflicts {
                replace: vec![],
                keep: vec![],
                backup: true,
            },
        ] {
            codes.push(j.call(&client, request).await.err().map(|e| e.code));
        }
        let args = cli.take_args();
        j.guard(
            &format!("{how}: nothing that could replace one goes ahead"),
            codes
                .iter()
                .all(|code| code.as_deref() == Some("agent_files_unchecked"))
                && args == read_only.repeat(codes.len()),
            json!({ "errors": codes, "args": args.len() }),
        );
    }
    let status = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let said = text(&status, "/agentsError");
    j.guard(
        "the status says it couldn't tell, instead of not linked",
        said.contains(banner),
        json!({ "has_the_reason": said.contains(banner) }),
    );
    cli.take_args();
    let reinstalled = j
        .call(&client, Request::ReinstallAgentsAnyway {})
        .await
        .map(|install| install["ok"] == true);
    let args = cli.take_args();
    j.guard(
        "the person can still say to reinstall anyway",
        reinstalled.as_ref().is_ok_and(|ok| *ok)
            && args[read_only.len()..] == ["ai", "reinstall", "--force"],
        json!({ "reinstalled": reinstalled.ok(), "args": args }),
    );

    j.step("the CLI says nothing is linked and gives no reason");
    cli.links(&[], json!([]));
    let mut unexplained = sandbox.read_json(&cli.dir.join("status.json"));
    let mut current = Vec::new();
    for installed in [json!(WITH_SETUP), json!(BEFORE_SETUP), Value::Null] {
        unexplained["assetsVersion"] = installed;
        cli.answers("status", unexplained.clone());
        let status = j
            .call(&client, Request::GetSetupStatus {})
            .await
            .expect("get_setup_status");
        current.push(status["agentFilesCurrent"].clone());
    }
    j.guard(
        "installed files with an unknown problem don't pass for an older version's or none",
        current == [true, false, false],
        json!({ "this_version": current[0], "older": current[1], "never": current[2] }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_run_on_a_released_desktop() {
    let sandbox = Sandbox::new();
    let cli = StandInCli::stage(&sandbox, WITH_SETUP);
    cli.links(&HARNESSES, json!([]));
    let installed = sandbox.read_json(&cli.dir.join("status.json"));
    cli.links(&[], json!([]));
    let mut never = sandbox.read_json(&cli.dir.join("status.json"));
    never["assetsVersion"] = Value::Null;
    cli.answers("status", never.clone());
    cli.answers("installs", installed.clone());
    sandbox.pin_cli(&cli.run);
    let mut j = Journey::new("first_run_on_a_released_desktop", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let read_only = ["ai", "status", "--json", "--read-only"];
    let installing = ["ai", "status", "--json"];

    j.step("the agent files were never installed");
    let got = setup(&mut j, &client).await;
    let args = cli.take_args();
    j.guard(
        "setup's own status only reads",
        got["agents"]["claude"]["linked"] == false && args == read_only,
        json!({ "args": args }),
    );
    let status = j
        .call(&client, Request::GetAiStatus {})
        .await
        .expect("get_ai_status");
    let args = cli.take_args();
    let count = |word: &str| args.iter().filter(|arg| *arg == word).count();
    j.guard(
        "the call a released desktop makes installs them, as it always has",
        status["installed"] == true
            && args.ends_with(&installing.map(String::from))
            && count("status") - count("--read-only") == 1,
        json!({ "installed": status["installed"], "args": args }),
    );

    j.step("a released desktop asks both of its questions at once, and the install takes a while");
    cli.answers("status", never.clone());
    cli.answers("installs", installed.clone());
    let mut started = never.clone();
    started["platforms"][0]["installed"] = json!(true);
    started["providers"][0]["linked"] = json!(true);
    cli.answers("started", started);
    for (part, file) in [
        ("half", ".claude/agents/herald.md"),
        ("rest", ".codex/agents/herald.toml"),
    ] {
        let file = file
            .split('/')
            .fold(cli.dir.join(part), |at, name| at.join(name));
        std::fs::create_dir_all(file.parent().expect("its dir")).expect("create its dir");
        std::fs::write(file, "Ours.\n").expect("write what the install brings");
    }
    let runs = cli.dir.join("install-runs");
    let _ = std::fs::remove_file(&runs);
    let (status, counts) = tokio::join!(client.get_ai_status(), client.agent_harness_counts());
    let linked = status.expect("get_ai_status").installed;
    let counts = counts.expect("agent_harness_counts");
    let counted = counts.iter().filter(|count| count.agents == 1).count();
    let ran = sandbox.read(&runs).unwrap_or_default().lines().count();
    j.guard(
        "one install runs, and both answers are from after it",
        ran == 1 && linked && counted == 2,
        json!({ "installs": ran, "all_linked": linked, "agents_counted": counted }),
    );
    cli.take_args();

    j.step("the agent files are there, in any state");
    let mut unlinked = never.clone();
    unlinked["assetsVersion"] = json!(WITH_SETUP);
    let mut linked = never.clone();
    linked["providers"][0]["linked"] = json!(true);
    let mut edited = never.clone();
    edited["edited"] = json!([{ "path": "herald.md", "affects": ["claude"] }]);
    let mut blocked = never;
    blocked["conflicts"] = json!([{ "path": "ship.md", "provider": "claude", "affects": ["claude"], "kind": "file", "kept": false }]);
    for (what, status) in [
        ("installed", installed),
        ("installed but not linked", unlinked),
        ("linked without a config", linked),
        ("maybe edited", edited),
        ("blocked by a conflict", blocked),
    ] {
        cli.answers("installs", status.clone());
        cli.answers("status", status);
        let mut args = Vec::new();
        for request in [Request::GetAiStatus {}, Request::AgentHarnessCounts {}] {
            j.call(&client, request).await.expect("read the status");
            args.extend(cli.take_args());
        }
        j.guard(
            &format!("{what}: it only reads"),
            args == read_only.repeat(2),
            json!({ "args": args }),
        );
    }

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_while_the_cli_updates() {
    let sandbox = Sandbox::new();
    let cli = StandInCli::stage(&sandbox, WITH_SETUP);
    cli.links(&HARNESSES, json!([]));
    sandbox.pin_cli(&cli.run);
    let mut j = Journey::new("setup_while_the_cli_updates", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("the CLI starts updating itself");
    let updating = cli.dir.join("updating");
    let update = tokio::spawn({
        let client = client.clone();
        async move { client.call(Request::UpdateHyprlayerCli {}).await.is_ok() }
    });
    let started = eventually(UPDATE, || updating.exists()).await;
    j.guard(
        "the update is running",
        started,
        json!({ "started": started }),
    );
    cli.take_args();

    j.step("setup is used meanwhile");
    let path = sandbox.home.join("thoughts").display().to_string();
    let calls = [
        ("the status", Request::GetSetupStatus {}),
        ("a repair", Request::RepairAgentBundle {}),
        (
            "an update of the agent files",
            Request::UpdateAgentBundle {},
        ),
        (
            "another version of them",
            Request::InstallAgentBundleVersion { version: None },
        ),
        (
            "settling a conflict",
            Request::ResolveAgentConflicts {
                replace: vec![path.clone()],
                keep: vec![],
                backup: true,
            },
        ),
    ];
    for (what, request) in calls {
        let error = j.call(&client, request).await.err().map(|e| e.code);
        let asked = cli.take_args();
        j.guard(
            &format!("{what} says the CLI is updating, and leaves it alone"),
            error.as_deref() == Some("cli_updating") && asked.is_empty(),
            json!({ "error": error, "asked": asked }),
        );
    }
    let checked = j
        .call(&client, Request::CheckThoughtsLocation { path })
        .await;
    j.guard(
        "checking a folder doesn't need the CLI",
        checked.is_ok(),
        json!({ "answered": checked.is_ok() }),
    );

    j.step("the update ends");
    std::fs::remove_file(&updating).expect("let the update end");
    let updated = update.await.expect("the update's call");
    let got = setup(&mut j, &client).await;
    j.guard(
        "the status answers again",
        updated && got["cli"] == "ok" && got["agents"]["claude"]["linked"] == true,
        json!({ "updated": updated, "cli": got["cli"], "claude": got["agents"]["claude"] }),
    );

    j.finish();
}

async fn repair(j: &mut Journey, client: &Arc<RpcClient>) -> Value {
    j.call(client, Request::RepairAgentBundle {})
        .await
        .expect("repair_agent_bundle")
}

fn names(repaired: &Value) -> Vec<String> {
    let conflicts = repaired["conflicts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    conflicts
        .iter()
        .map(|conflict| {
            let path = PathBuf::from(text(conflict, "/path"));
            let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
            let end = parts[parts.len().saturating_sub(3)..].join("/");
            format!("{end}: {}", text(conflict, "/kind"))
        })
        .collect()
}

async fn resolve(
    j: &mut Journey,
    client: &Arc<RpcClient>,
    replace: &[&PathBuf],
    keep: &[&PathBuf],
    backup: bool,
) -> Value {
    let listed = |paths: &[&PathBuf]| paths.iter().map(|p| p.display().to_string()).collect();
    let request = Request::ResolveAgentConflicts {
        replace: listed(replace),
        keep: listed(keep),
        backup,
    };
    match j.call(client, request).await {
        Ok(answer) => answer,
        Err(e) => json!(e.code),
    }
}

fn wait_for_event(state_dir: &Path, expected: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    let path = state_dir.join("events.log");
    while Instant::now() < deadline {
        if std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .any(|line| line == expected)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn symlinks_refused_here() -> bool {
    #[cfg(windows)]
    {
        let temp = std::env::temp_dir();
        let link = temp.join(format!("hl-e2e-probe-{}", std::process::id()));
        let made = std::os::windows::fs::symlink_dir(&temp, &link).is_ok();
        let _ = std::fs::remove_dir(&link);
        !made
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_update_offer() {
    let mut sandbox = Sandbox::new();
    let state_dir = sandbox.root.join("fake-pm");
    std::fs::create_dir_all(&state_dir).expect("create fake-pm dir");
    let bin_dir = sandbox.root.join("bin");
    let source = PathBuf::from(env!("CARGO_BIN_EXE_fake_cli_pm"));
    let ext = std::env::consts::EXE_SUFFIX;
    for name in ["hyprlayer", "brew", "winget", "scoop"] {
        let dest = bin_dir.join(format!("{name}{ext}"));
        let _ = std::fs::remove_file(&dest);
        hyprlayer_core::process::copy_executable(&source, &dest).expect("copy fake_cli_pm");
    }
    let settings_path = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&settings_path);
    settings["binaryOverrides"]
        .as_object_mut()
        .expect("overrides")
        .remove("hyprlayer");
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("write settings");
    let cli_cfg_path = sandbox.cli_config();
    let mut cli_cfg = sandbox.read_json(&cli_cfg_path);
    cli_cfg["disableUpdateCheck"] = json!(false);
    std::fs::write(
        &cli_cfg_path,
        serde_json::to_vec_pretty(&cli_cfg).expect("encode cli config"),
    )
    .expect("write cli config");
    sandbox.set_env("FAKE_CLI_PM_DIR", state_dir.as_os_str());
    sandbox.set_env("FAKE_CLI_CONFIG", cli_cfg_path.as_os_str());
    sandbox.set_env("HYPRLAYER_CLI_AUTO_UPDATE_TIMEOUT_SECS", "8");

    let set_state = |file: &str, value: Option<&str>| {
        let path = state_dir.join(file);
        match value {
            Some(v) => std::fs::write(&path, format!("{v}\n")).expect("write pm state"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    };
    let set_marker = |origin: &str| {
        std::fs::write(
            bin_dir.join("hyprlayer.install-method"),
            format!("{origin}\n"),
        )
        .expect("write marker");
    };
    set_state("current_version.txt", Some(BEFORE_SETUP));
    set_state("available_version.txt", Some(RECOMMENDED));
    set_marker("homebrew");

    let expected_required = symlinks_refused_here();
    let expected_during_auto = match expected_required {
        true => json!({ "version": RECOMMENDED, "required": true }),
        false => Value::Null,
    };
    let mut j = Journey::new("cli_update_offer", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("a missing CLI offers no update");
    pin(
        &mut j,
        &client,
        BinaryKind::Hyprlayer,
        &sandbox.root.join("absent").join("hyprlayer"),
    )
    .await;
    let missing = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    j.guard(
        "missing CLI has no update offer",
        text(&missing, "/cli/binary/state/state") == "missing"
            && missing["cli"]["update"].is_null(),
        json!({ "state": missing["cli"]["binary"]["state"], "update": missing["cli"]["update"] }),
    );

    j.step("CLI 1.6.5 offers an update without being marked TooOld");
    j.call(
        &client,
        Request::SetBinaryOverride {
            kind: BinaryKind::Hyprlayer,
            path: None,
        },
    )
    .await
    .expect("clear override");
    let before = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let required_matches = before["cli"]["update"]["required"] == json!(expected_required);
    j.guard(
        "state stays ok, update recommends 1.6.7, and git has no update offer",
        text(&before, "/cli/binary/state/state") == "ok"
            && text(&before, "/cli/binary/version") == BEFORE_SETUP
            && text(&before, "/cli/update/version") == RECOMMENDED
            && required_matches
            && before["git"]["update"].is_null(),
        json!({
            "state": text(&before, "/cli/binary/state/state"),
            "version": text(&before, "/cli/binary/version"),
            "updateVersion": text(&before, "/cli/update/version"),
            "requiredMatchesPlatform": required_matches,
            "gitUpdate": before["git"]["update"],
        }),
    );

    j.step("CLI 1.6.6 recommends 1.6.7 as optional, never required");
    set_state("current_version.txt", Some(WITH_SETUP));
    j.call(&client, Request::RedetectBinaries {})
        .await
        .expect("redetect");
    let on_166 = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    j.guard(
        "CLI 1.6.6 offers 1.6.7 with required false",
        text(&on_166, "/cli/binary/state/state") == "ok"
            && text(&on_166, "/cli/binary/version") == WITH_SETUP
            && on_166["cli"]["update"] == json!({ "version": RECOMMENDED, "required": false }),
        json!({
            "state": text(&on_166, "/cli/binary/state/state"),
            "version": text(&on_166, "/cli/binary/version"),
            "update": on_166["cli"]["update"],
        }),
    );
    set_state("current_version.txt", Some(BEFORE_SETUP));
    j.call(&client, Request::RedetectBinaries {})
        .await
        .expect("redetect");

    j.step("manual self-update is not blocked by TooOld and clears the offer");
    let updated = j
        .call(&client, Request::UpdateHyprlayerCli {})
        .await
        .expect("update_hyprlayer_cli");
    let after = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    j.guard(
        "update_hyprlayer_cli runs on 1.6.5 and the offer clears at 1.6.7",
        updated["ok"] == json!(true)
            && text(&after, "/cli/binary/version") == RECOMMENDED
            && after["cli"]["update"].is_null(),
        json!({
            "ok": updated["ok"],
            "version": text(&after, "/cli/binary/version"),
            "update": after["cli"]["update"],
        }),
    );
    set_state("current_version.txt", Some(RECOMMENDED_RC));
    j.call(&client, Request::RedetectBinaries {})
        .await
        .expect("redetect");
    let rc = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    j.guard(
        "1.6.7-rc.1 offers no update either",
        rc["cli"]["update"].is_null(),
        json!({ "version": text(&rc, "/cli/binary/version"), "update": rc["cli"]["update"] }),
    );

    j.step("an in-flight auto-update suppresses the offer, and completion keeps it clear");
    set_state("current_version.txt", Some(BEFORE_SETUP));
    set_state("available_version.txt", Some(RECOMMENDED));
    set_state("events.log", None);
    set_state("check_delay_ms.txt", Some("1200"));
    set_state("upgrade_delay_ms.txt", Some("2500"));
    j.call(&client, Request::RedetectBinaries {})
        .await
        .expect("redetect");
    let pre = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("get_setup_status");
    let c_auto = server.client();
    let auto_task = tokio::spawn(async move {
        c_auto
            .auto_update_hyprlayer_cli("0.11.0".into())
            .await
            .expect("auto_update")
    });
    let saw_check = wait_for_event(&state_dir, "check:start");
    let during_check = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("status during check");
    let saw_upgrade = wait_for_event(&state_dir, "upgrade:start");
    let during_upgrade = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .err()
        .map(|e| e.code);
    let outcome = auto_task.await.expect("join auto_update");
    let after_auto = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("status after auto_update");
    let during_check_ok = during_check["cli"]["update"] == expected_during_auto;
    j.guard(
        "offer hides during check unless required, upgrade reports cli_updating, and 1.6.7 keeps it cleared",
        text(&pre, "/cli/update/version") == RECOMMENDED
            && saw_check
            && during_check_ok
            && saw_upgrade
            && during_upgrade.as_deref() == Some("cli_updating")
            && outcome
                == CliAutoUpdateOutcome::Updated {
                    from: Some(BEFORE_SETUP.into()),
                    to: RECOMMENDED.into(),
                    origin: CliInstallOrigin::Homebrew,
                }
            && text(&after_auto, "/cli/binary/version") == RECOMMENDED
            && after_auto["cli"]["update"].is_null(),
        json!({
            "before": text(&pre, "/cli/update/version"),
            "duringCheckMatchesPlatform": during_check_ok,
            "duringUpgrade": during_upgrade,
            "afterVersion": text(&after_auto, "/cli/binary/version"),
            "afterUpdate": after_auto["cli"]["update"],
        }),
    );

    j.step("failed or skipped auto-update brings the offer back");
    set_state("current_version.txt", Some(BEFORE_SETUP));
    set_state("available_version.txt", Some(RECOMMENDED));
    set_state("events.log", None);
    set_state("check_delay_ms.txt", Some("600"));
    set_state("upgrade_delay_ms.txt", None);
    set_state("upgrade_fail.flag", Some("1"));
    j.call(&client, Request::RedetectBinaries {})
        .await
        .expect("redetect");
    let c_fail = server.client();
    let fail_task = tokio::spawn(async move {
        c_fail
            .auto_update_hyprlayer_cli("0.12.0".into())
            .await
            .expect("auto_update fail")
    });
    let saw_fail_check = wait_for_event(&state_dir, "check:start");
    let during_fail = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("status during failed check");
    let fail_outcome = fail_task.await.expect("join failed auto_update");
    let after_fail = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("status after failed auto_update");
    set_state("upgrade_fail.flag", None);
    set_state("check_delay_ms.txt", None);
    set_marker("scoop");
    let skip_outcome = client
        .auto_update_hyprlayer_cli("0.13.0".into())
        .await
        .expect("auto_update skip");
    let after_skip = j
        .call(&client, Request::GetSetupStatus {})
        .await
        .expect("status after skipped auto_update");
    let during_fail_ok = during_fail["cli"]["update"] == expected_during_auto;
    j.guard(
        "failed and skipped runs leave 1.6.5 offering 1.6.7 again",
        saw_fail_check
            && during_fail_ok
            && matches!(fail_outcome, CliAutoUpdateOutcome::Failed { .. })
            && text(&after_fail, "/cli/update/version") == RECOMMENDED
            && skip_outcome
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::Scoop,
                    },
                }
            && text(&after_skip, "/cli/update/version") == RECOMMENDED,
        json!({
            "duringFailMatchesPlatform": during_fail_ok,
            "afterFail": text(&after_fail, "/cli/update/version"),
            "afterSkip": text(&after_skip, "/cli/update/version"),
        }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_cli_routes() {
    let sandbox = Sandbox::new();
    let appdata = sandbox.root.join("win-appdata");
    let config_dir = appdata.join("hyprlayer");
    let real_log = sandbox.root.join("real-cli.log");
    let log_path = real_log.display().to_string().replace('\\', "/");
    let real_cli = sandbox.write_script(
        &sandbox.root.join("real-hyprlayer"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{log_path}'\n[ \"$1\" = --version ] && echo 'hyprlayer {RECOMMENDED}'\n",
        ),
    );
    let wrapper = PathBuf::from(env!("CARGO_BIN_EXE_sandbox_cli"));
    let run = |args: &[&str]| {
        Command::new(&wrapper)
            .args(args)
            .env_clear()
            .envs(sandbox.server_env())
            .env("APPDATA", &appdata)
            .env("HYPRLAYER_E2E_CLI_VERSION", RECOMMENDED)
            .env("HYPRLAYER_E2E_REAL_CLI", &real_cli)
            .output()
            .expect("run sandbox_cli")
    };
    let real_calls = || std::fs::read_to_string(&real_log).unwrap_or_default();

    let mut j = Journey::new("sandbox_cli_routes", &sandbox);

    j.step("seeded sandbox answers ai status with four linked providers");
    std::fs::create_dir_all(
        config_dir
            .join(hyprlayer_e2e::windows_cli::STORE_DIR)
            .join(RECOMMENDED),
    )
    .expect("seed e2e-agents");
    let read_only = run(&["ai", "status", "--json", "--read-only"]);
    let plain = run(&["ai", "status", "--json"]);
    let parsed: Value = serde_json::from_slice(&read_only.stdout).expect("parse status json");
    let providers: Vec<(String, bool)> = parsed["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| (text(p, "/id"), p["linked"] == json!(true)))
        .collect();
    j.guard(
        "both status forms succeed offline with all four providers linked",
        read_only.status.success()
            && plain.status.success()
            && real_calls().is_empty()
            && parsed["installed"] == json!(true)
            && providers
                == vec![
                    ("claude".into(), true),
                    ("codex".into(), true),
                    ("opencode".into(), true),
                    ("antigravity".into(), true),
                ],
        json!({ "installed": parsed["installed"], "providers": providers, "realCalls": real_calls() }),
    );

    j.step("empty sandbox reports unlinked and ai reinstall links without invoking the real CLI");
    std::fs::remove_dir_all(&config_dir).expect("clear sandbox config dir");
    let empty_status = run(&["ai", "status", "--json", "--read-only"]);
    let empty_json: Value =
        serde_json::from_slice(&empty_status.stdout).expect("parse empty status");
    let untouched = !config_dir.exists();
    let reinstalls = [
        run(&["ai", "reinstall"]),
        run(&["ai", "reinstall", "--force"]),
        run(&["ai", "reinstall", "--unpin"]),
        run(&["ai", "reinstall", "--version", RECOMMENDED]),
    ];
    let after = run(&["ai", "status", "--json", "--read-only"]);
    let after_json: Value = serde_json::from_slice(&after.stdout).expect("parse after status");
    j.guard(
        "empty status stays read-only and unlinked, and reinstall flips it without touching the real CLI",
        empty_status.status.success()
            && untouched
            && empty_json["installed"] == json!(false)
            && reinstalls.iter().all(|out| out.status.success())
            && after_json["installed"] == json!(true)
            && real_calls().is_empty(),
        json!({
            "emptyInstalled": empty_json["installed"],
            "untouched": untouched,
            "reinstallsOk": reinstalls.iter().all(|out| out.status.success()),
            "afterInstalled": after_json["installed"],
            "realCalls": real_calls(),
        }),
    );

    j.step("disallowed flags are refused and --version passes through");
    let outside = sandbox.root.join("outside.json").display().to_string();
    let refused = [
        run(&["ai", "reinstall", "--bogus"]),
        run(&["ai", "reinstall", "--config-file", &outside]),
        run(&["ai", "resolve", "--json"]),
        run(&["thoughts", "init", "--yes", "--directory", "~/bad"]),
    ];
    let version = run(&["--version"]);
    j.guard(
        "disallowed calls never reach the real CLI, while --version does",
        refused.iter().all(|out| !out.status.success())
            && version.status.success()
            && String::from_utf8_lossy(&version.stdout).trim()
                == format!("hyprlayer {RECOMMENDED}")
            && real_calls().trim() == "--version",
        json!({
            "allRefused": refused.iter().all(|out| !out.status.success()),
            "version": String::from_utf8_lossy(&version.stdout).trim(),
            "realCalls": real_calls().trim(),
        }),
    );

    j.finish();
}
