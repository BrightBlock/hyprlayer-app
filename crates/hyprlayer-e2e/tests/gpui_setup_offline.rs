use std::time::Duration;

use gpui::{AppContext as _, Entity};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_desktop::desktop::Setup;
use hyprlayer_desktop::features::onboarding::Onboarding;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);
const AGENTS: Duration = Duration::from_secs(120);
const RECONNECT: Duration = Duration::from_secs(60);

fn setup(d: &Value) -> &Value {
    &d["setup"]
}

fn step(d: &Value) -> u64 {
    d["setup"]["step"].as_u64().unwrap_or(0)
}

fn state(d: &Value) -> &str {
    d["connection"]["state"].as_str().unwrap_or_default()
}

fn wizard(shell: &Shell) -> Option<Entity<Onboarding>> {
    shell.cx.read(|cx| match &shell.desktop.read(cx).setup {
        Setup::Shown(w, _) => Some(w.clone()),
        Setup::Opening { .. } | Setup::Hidden => None,
    })
}

fn pin_hyprlayer(sandbox: &Sandbox, path: &std::path::Path) {
    let file = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&file);
    settings["binaryOverrides"]["hyprlayer"] = json!(path);
    std::fs::write(
        &file,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("repin hyprlayer");
}

fn notice(d: &Value) -> &Value {
    &d["tour"]["view"]["notice"]
}

#[test]
fn gpui_setup_offline() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.link_agent_bundle();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_setup_offline", &sandbox);
    let cli = sandbox.cli_config();
    let held = cli.with_extension("json.held");
    std::fs::rename(&cli, &held).expect("hold the CLI config aside");
    pin_hyprlayer(&sandbox, &sandbox.root.join("absent").join("hyprlayer"));
    let settings = sandbox.app_config.join("settings.json");
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("with no CLI found, the CLIs step offers installers and a manual route");
    let (picker, d) = shell.wait(SETTLE, |d| {
        step(d) == 1
            && setup(d)["state"]["loading"] == json!(false)
            && setup(d)["state"]["cli"]["state"] == json!("Missing")
            && setup(d)["state"]["methods"].is_array()
    });
    j.guard(
        "the picker shows, with Next disabled",
        picker && setup(&d)["canContinue"] == json!(false) && painted(&d, "setup-locate:hyprlayer"),
        json!({ "cli": setup(&d)["state"]["cli"]["state"] }),
    );

    j.step("with the server down, Install, Locate and Re-detect write nothing and say why");
    let pins = std::fs::read(&settings).ok();
    io.handle().block_on(server.kill());
    let (lost, d) = shell.wait(SETTLE, |d| state(d) == "lost");
    let install = setup(&d)["state"]["methods"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["inTerminal"] == json!(false))
        .map(|m| format!("setup-install:{}", m["id"].as_str().unwrap_or_default()))
        .find(|id| painted(&d, id));
    let installed = match &install {
        Some(id) => {
            shell.click(id);
            let (failed, _) = shell.wait(SETTLE, |d| {
                setup(d)["state"]["failures"]
                    .as_array()
                    .is_some_and(|f| !f.is_empty())
                    || setup(d)["state"]["terminal"]["view"]["error"].is_string()
            });
            failed
        }
        None => true,
    };
    j.guard(
        "an install says it couldn't, where a package manager is found",
        lost && installed,
        json!({}),
    );
    let w = wizard(&shell).expect("the wizard is up");
    let target = sandbox
        .root
        .join("elsewhere")
        .join("hyprlayer")
        .display()
        .to_string();
    shell.cx.update(|cx| {
        w.update(cx, |w, cx| {
            w.set_override(BinaryKind::Hyprlayer, target, cx)
        })
    });
    let (refused, d) = shell.wait(SETTLE, |d| setup(d)["state"]["locateError"].is_string());
    j.guard(
        "a located path is refused with the reason",
        refused && painted(&d, "setup-locate:hyprlayer"),
        json!({}),
    );
    let window = shell.window;
    let _ = shell.cx.update_window(window.into(), |_, window, cx| {
        w.update(cx, |w, cx| w.redetect(window, cx));
    });
    let d = shell.dump();
    j.guard(
        "nothing was written, and the step is kept",
        std::fs::read(&settings).ok() == pins && step(&d) == 1 && !cli.exists(),
        json!({ "step": step(&d) }),
    );

    j.step("with the server back, the CLI is found and setup reaches the thoughts step");
    pin_hyprlayer(&sandbox, &sandbox.hyprlayer);
    std::fs::rename(&held, &cli).expect("put the CLI config back");
    drop(server);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let (found, d_found) = shell.wait(AGENTS, |d| {
        state(d) == "connected"
            && setup(d)["state"]["cli"]["state"] == json!("Ok")
            && setup(d)["canContinue"] == json!(true)
    });
    let failures_cleared = setup(&d_found)["state"]["failures"]
        .as_array()
        .is_some_and(|f| f.is_empty())
        && !painted(&d_found, "setup-install-retry");
    shell.click("setup-next");
    let (lead, _) = shell.wait(SETTLE, |d| {
        step(d) == 2 && setup(d)["canContinue"] == json!(true)
    });
    shell.click("setup-next");
    let (thoughts, _) = shell.wait(SETTLE, |d| {
        step(d) == 3 && setup(d)["state"]["canSubmit"] == json!(true)
    });
    j.guard(
        "setup clears resolved failures and carries on",
        found && failures_cleared && lead && thoughts,
        json!({ "failuresCleared": failures_cleared }),
    );

    j.step("with the server down, Set up says why and keeps the step");
    let before = std::fs::read(&cli).ok();
    io.handle().block_on(server.kill());
    shell.wait(SETTLE, |d| state(d) == "lost");
    shell.click("setup-submit");
    let (failed, d) = shell.wait(SETTLE, |d| setup(d)["state"]["error"].is_string());
    j.guard(
        "the error shows with the wizard still at the thoughts step",
        failed && step(&d) == 3 && setup(&d)["state"]["busy"] == json!(false),
        json!({ "error": setup(&d)["state"]["error"] }),
    );
    j.guard(
        "the CLI config is untouched",
        std::fs::read(&cli).ok() == before,
        json!({}),
    );

    j.step(
        "with the server back, Set up finishes, and first run waits for a project until Help starts it",
    );
    drop(server);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    shell.wait(RECONNECT, |d| state(d) == "connected");
    shell.click("setup-error-dismiss");
    shell.click("setup-submit");
    let (closed, _) = shell.wait(SETTLE, |d| d["setup"].is_null());
    let (owed, d) = shell.wait(SETTLE, |d| {
        d["tour"]["decided"] == json!(true) && d["tour"]["firstRunOwed"] == json!(true)
    });
    let waiting = d["tour"]["active"].is_null();
    shell.chord("search.open");
    shell.type_text("Take the Tour");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "search:command:help.tour"));
    let picked = listed && shell.click("search:command:help.tour");
    let (started, _) = shell.wait(SETTLE, |d| d["tour"]["active"]["step"] == json!("fr.intro"));
    j.guard(
        "the wizard closes with no tour, and Help › Take the tour opens first run",
        closed && owed && waiting && picked && started,
        json!({ "closed": closed, "owed": owed, "waiting": waiting, "picked": picked, "started": started }),
    );

    j.step("the tour's server need waits for the server");
    shell.click("tour-next");
    shell.wait(SETTLE, |d| d["tour"]["active"]["step"] == json!("fr.how"));
    shell.click("tour-next");
    let (project, d) = shell.wait(SETTLE, |d| {
        d["tour"]["active"]["step"] == json!("fr.open") && notice(d).is_string()
    });
    j.guard(
        "with the server up, the project step asks for a project",
        project && d["tour"]["view"]["fix"] == json!("Open a project…"),
        json!({ "notice": notice(&d), "fix": d["tour"]["view"]["fix"] }),
    );
    io.handle().block_on(server.kill());
    let (down, d) = shell.wait(SETTLE, |d| d["tour"]["view"]["fix"] == json!("Try again"));
    j.guard(
        "with it down, the step says the server isn't answering and offers Try again",
        down,
        json!({ "notice": notice(&d) }),
    );
    shell.click("tour-fix");
    let d = shell.dump();
    j.guard(
        "Try again looks again and keeps waiting",
        d["tour"]["active"]["attempt"] == json!(1)
            && d["tour"]["view"]["fix"] == json!("Try again"),
        json!({ "attempt": d["tour"]["active"]["attempt"] }),
    );
    drop(server);
    let server = io.handle().block_on(Server::start(&sandbox));
    let (back, d) = shell.wait(RECONNECT, |d| {
        d["tour"]["view"]["fix"] == json!("Open a project…")
    });
    j.guard(
        "once the server is back the step moves on to its next need",
        back && d["tour"]["active"]["step"] == json!("fr.open"),
        json!({ "notice": notice(&d) }),
    );

    shell.quit();
    drop(server);

    j.step("install methods error recovers on reconnect while Locate stays available");
    {
        let mut s_m = Sandbox::new();
        std::fs::remove_file(s_m.cli_config()).expect("remove CLI config");
        pin_hyprlayer(&s_m, &s_m.root.join("absent").join("hyprlayer"));
        let pm_dir = s_m.root.join("slow-pm");
        std::fs::create_dir_all(&pm_dir).expect("slow-pm dir");
        let slow_flag = s_m.root.join("slow-version");
        let started_flag = s_m.root.join("methods-started");
        std::fs::write(&slow_flag, "1").expect("arm slow version");

        #[cfg(target_os = "macos")]
        const PM: &str = "brew";
        #[cfg(target_os = "linux")]
        const PM: &str = "yay";
        #[cfg(windows)]
        const PM: &str = "winget";

        let script = format!(
            "#!/bin/sh\n\
             if [ -f '{slow}' ]; then\n\
               echo 1 > '{started}'\n\
               sleep 5\n\
             fi\n\
             echo '1.0.0'\n\
             exit 0\n",
            slow = slow_flag.display(),
            started = started_flag.display(),
        );
        s_m.write_script(&pm_dir.join(PM), &script);
        s_m.write_script(&s_m.root.join("bin").join(PM), &script);
        #[cfg(unix)]
        {
            let sh = s_m.root.join("login-shell").join("sh");
            std::fs::create_dir_all(sh.parent().expect("shell dir")).expect("shell dir");
            let body = format!(
                "#!/bin/sh\n[ \"$1\" = -lic ] && exit 1\nPATH='{}:{}:/usr/bin:/bin'\nexport PATH\nexec /bin/sh -c \"$2\"\n",
                pm_dir.display(),
                s_m.root.join("bin").display(),
            );
            hyprlayer_core::process::write_executable(&sh, &body).expect("write shell");
            s_m.set_env("SHELL", sh);
        }
        #[cfg(windows)]
        {
            let bin = s_m.root.join("bin");
            let path = std::env::join_paths([pm_dir.as_path(), bin.as_path()])
                .expect("join stand-in pm path");
            s_m.set_env("PATH", path);
        }

        let mut srv_m = io.handle().block_on(Server::start(&s_m));
        let mut sh_m = Shell::open_fresh(&io, &s_m);
        let (clis_up, _) = sh_m.wait(SETTLE, |d| {
            step(d) == 1 && setup(d)["state"]["loading"] == json!(false) && started_flag.exists()
        });
        io.handle().block_on(srv_m.kill());
        let (methods_err, d_err) = sh_m.wait(SETTLE, |d| {
            state(d) == "lost"
                && setup(d)["state"]["methodsError"].is_string()
                && painted(d, "setup-methods-retry")
        });
        let locate_kept = painted(&d_err, "setup-locate:hyprlayer");
        std::fs::remove_file(&slow_flag).expect("disarm slow version");
        drop(srv_m);
        let srv_m = io.handle().block_on(Server::start(&s_m));
        let (recovered, _) = sh_m.wait(RECONNECT, |d| {
            state(d) == "connected"
                && setup(d)["state"]["methodsError"].is_null()
                && setup(d)["state"]["methods"]
                    .as_array()
                    .is_some_and(|m| !m.is_empty())
        });
        // windows: Apple command line tools installer only runs on macOS
        #[cfg(target_os = "macos")]
        let apple_ok = {
            let mut s_ap = Sandbox::new();
            std::fs::remove_file(s_ap.cli_config()).expect("remove CLI config");
            let absent_git = s_ap.root.join("absent").join("git");
            let settings_ap = s_ap.app_config.join("settings.json");
            let mut settings_json = s_ap.read_json(&settings_ap);
            settings_json["binaryOverrides"]["git"] = json!(absent_git);
            std::fs::write(
                &settings_ap,
                serde_json::to_vec_pretty(&settings_json).expect("encode settings"),
            )
            .expect("write settings");

            let ap_bin = s_ap.root.join("ap-bin");
            std::fs::create_dir_all(&ap_bin).expect("ap-bin");
            s_ap.write_script(&ap_bin.join("xcode-select"), "#!/bin/sh\nexit 0\n");
            let sh = s_ap.root.join("login-shell").join("sh");
            std::fs::create_dir_all(sh.parent().expect("shell dir")).expect("shell dir");
            let body = format!(
                "#!/bin/sh\n[ \"$1\" = -lic ] && exit 1\nPATH='{}:/usr/bin:/bin'\nexport PATH\nexec /bin/sh -c \"$2\"\n",
                ap_bin.display(),
            );
            hyprlayer_core::process::write_executable(&sh, &body).expect("write shell");
            s_ap.set_env("SHELL", sh);
            s_ap.set_env("PATH", format!("{}:/usr/bin:/bin", ap_bin.display()));

            let mut srv_ap = io.handle().block_on(Server::start(&s_ap));
            let mut sh_ap = Shell::open_fresh(&io, &s_ap);
            let (apple_btn, _) = sh_ap.wait(SETTLE, |d| {
                step(d) == 1 && painted(d, "setup-install:git:appletools")
            });
            sh_ap.click("setup-install:git:appletools");
            let (waiting, _) = sh_ap.wait(SETTLE, |d| {
                setup(d)["state"]["appleWaiting"] == json!(true)
                    && painted(d, "setup-apple-cancel")
                    && setup(d)["canContinue"] == json!(false)
            });
            io.handle().block_on(srv_ap.kill());
            sh_ap.wait(SETTLE, |d| state(d) == "lost");
            drop(srv_ap);
            let srv_ap = io.handle().block_on(Server::start(&s_ap));
            let (still_live, _) = sh_ap.wait(RECONNECT, |d| {
                state(d) == "connected" && setup(d)["state"]["appleWaiting"] == json!(true)
            });
            sh_ap.click("setup-apple-cancel");
            let (cancelled, _) = sh_ap.wait(SETTLE, |d| {
                setup(d)["state"]["appleWaiting"] == json!(false)
                    && setup(d)["state"]["installing"] == json!(false)
                    && painted(d, "setup-install:git:appletools")
            });
            sh_ap.click("setup-install:git:appletools");
            sh_ap.wait(SETTLE, |d| setup(d)["state"]["appleWaiting"] == json!(true));
            std::fs::create_dir_all(s_ap.root.join("absent")).expect("absent dir");
            s_ap.write_script(
                &absent_git,
                &format!("#!/bin/sh\nexec '{}' \"$@\"\n", s_ap.git.display()),
            );
            let (completed, _) = sh_ap.wait(SETTLE, |d| {
                setup(d)["state"]["appleWaiting"] == json!(false)
                    && setup(d)["state"]["git"]["state"] == json!("Ok")
                    && setup(d)["canContinue"] == json!(true)
            });
            sh_ap.quit();
            drop(srv_ap);
            apple_btn && waiting && still_live && cancelled && completed
        };
        #[cfg(not(target_os = "macos"))]
        let apple_ok = true;

        j.guard(
            "methods failure shows Try again and keeps Locate, recovers on reconnect, and Apple's installer wait recovers",
            clis_up && methods_err && locate_kept && recovered && apple_ok,
            json!({
                "methodsErr": methods_err,
                "locateKept": locate_kept,
                "recovered": recovered,
                "appleOk": apple_ok,
            }),
        );
        sh_m.quit();
        drop(srv_m);
    }

    j.step("after a failed first connect behind the server dialog, reconnecting opens setup in that same launch");
    {
        let s_retry = Sandbox::new();
        std::fs::remove_file(s_retry.cli_config()).expect("remove CLI config");
        let mut sh_retry = Shell::open_fresh(&io, &s_retry);
        let (blocked, _) = sh_retry.wait(SETTLE, |d| {
            state(d) == "blocked" && painted(d, "hosts-dialog")
        });
        let srv_retry = io.handle().block_on(Server::start(&s_retry));
        let (connected, _) = sh_retry.wait(RECONNECT, |d| {
            state(d) == "connected" && !painted(d, "hosts-dialog")
        });
        let (setup_opened, _) = sh_retry.wait(Duration::from_secs(10), |d| {
            setup(d)["done"].is_object() && painted(d, "setup-exit")
        });
        j.guard(
            "a launch blocked behind the connection dialog still opens setup once the server connects",
            blocked && connected && setup_opened,
            json!({
                "blocked": blocked,
                "connected": connected,
                "setupOpened": setup_opened,
            }),
        );
        sh_retry.quit();
        drop(srv_retry);
    }

    j.finish();
}
