//! Setup and the tour with the server down: each action writes nothing, says why and keeps its
//! step, then carries on once the server is back. Needs `--features gpui`.

use std::time::Duration;

use gpui::Entity;
use hyprlayer_desktop::desktop::Setup;
use hyprlayer_desktop::features::onboarding::Onboarding;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const AGENTS: Duration = Duration::from_secs(120);
/// The connection's own pacing brings it back.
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
        Setup::Hidden => None,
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
    let sandbox = Sandbox::with_bundle_status(env!("CARGO_BIN_EXE_cli_bundle_status"));
    let mut j = Journey::new("gpui_setup_offline", &sandbox);
    let cli = sandbox.cli_config();
    let held = cli.with_extension("json.held");
    std::fs::rename(&cli, &held).expect("hold the CLI config aside");
    pin_hyprlayer(&sandbox, &sandbox.root.join("absent").join("hyprlayer"));
    let settings = sandbox.app_config.join("settings.json");
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("with no CLI found, the CLI step offers installers and a manual route");
    let (named, _) = shell.wait(SETTLE, |d| {
        step(d) == 1 && setup(d)["canContinue"] == json!(true)
    });
    shell.click("setup-next");
    let (picker, d) = shell.wait(SETTLE, |d| {
        step(d) == 2
            && setup(d)["state"]["installed"] == json!(false)
            && setup(d)["state"]["methods"].is_array()
    });
    j.guard(
        "the picker shows, with Next disabled",
        named && picker && setup(&d)["canContinue"] == json!(false) && painted(&d, "setup-locate"),
        json!({ "installed": setup(&d)["state"]["installed"] }),
    );

    j.step("with the server down, Install, Locate and Re-detect write nothing and say why");
    let pins = std::fs::read(&settings).ok();
    io.handle().block_on(server.kill());
    let (lost, d) = shell.wait(SETTLE, |d| state(d) == "lost");
    // An in-terminal method would wait for a client and run its install line on reconnect.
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
                setup(d)["state"]["installError"].is_string()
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
    shell
        .cx
        .update(|cx| w.update(cx, |w, cx| w.set_override(target, cx)));
    let (refused, d) = shell.wait(SETTLE, |d| setup(d)["state"]["locateError"].is_string());
    j.guard(
        "a located path is refused with the reason",
        refused && painted(&d, "setup-locate"),
        json!({}),
    );
    shell.cx.update(|cx| w.update(cx, |w, cx| w.redetect(cx)));
    let d = shell.dump();
    j.guard(
        "nothing was written, and the step is kept",
        std::fs::read(&settings).ok() == pins && step(&d) == 2 && !cli.exists(),
        json!({ "step": step(&d) }),
    );

    j.step("with the server back, the CLI is found and setup reaches the thoughts step");
    pin_hyprlayer(&sandbox, &sandbox.hyprlayer);
    std::fs::rename(&held, &cli).expect("put the CLI config back");
    drop(server);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let (found, _) = shell.wait(RECONNECT, |d| {
        state(d) == "connected" && setup(d)["state"]["installed"] == json!(true)
    });
    shell.click("setup-next");
    let (agents, _) = shell.wait(AGENTS, |d| {
        step(d) == 3 && setup(d)["state"]["installed"] == json!(true)
    });
    shell.click("setup-next");
    let (thoughts, _) = shell.wait(SETTLE, |d| {
        step(d) == 4 && setup(d)["state"]["canSubmit"] == json!(true)
    });
    j.guard("setup carries on", found && agents && thoughts, json!({}));

    j.step("with the server down, Set up says why and keeps the step");
    let before = std::fs::read(&cli).ok();
    io.handle().block_on(server.kill());
    shell.wait(SETTLE, |d| state(d) == "lost");
    shell.click("setup-submit");
    let (failed, d) = shell.wait(SETTLE, |d| setup(d)["state"]["error"].is_string());
    j.guard(
        "the error shows with the wizard still at the thoughts step",
        failed && step(&d) == 4 && setup(&d)["state"]["busy"] == json!(false),
        json!({ "error": setup(&d)["state"]["error"] }),
    );
    j.guard(
        "the CLI config is untouched",
        std::fs::read(&cli).ok() == before,
        json!({}),
    );

    j.step("with the server back, Set up finishes, and first run waits for a project until Help starts it");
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
    j.finish();
}
