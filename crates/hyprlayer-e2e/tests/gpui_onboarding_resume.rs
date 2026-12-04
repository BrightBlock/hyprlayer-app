//! Leaving setup and coming back: Exit setup, the sidebar's "Setup required.", a relaunch on a
//! config still missing, and the what's-new card a relaunched setup ends on. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, release, Shell};
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const AGENTS: Duration = Duration::from_secs(120);

fn setup(d: &Value) -> &Value {
    &d["setup"]
}

fn step(d: &Value) -> u64 {
    d["setup"]["step"].as_u64().unwrap_or(0)
}

/// Past the name, once its prefill has landed.
fn to_cli(shell: &mut Shell) -> bool {
    let (named, _) = shell.wait(SETTLE, |d| {
        step(d) == 1 && setup(d)["canContinue"] == json!(true)
    });
    shell.click("setup-next");
    let (at, _) = shell.wait(SETTLE, |d| step(d) == 2);
    named && at
}

#[test]
fn gpui_onboarding_resume() {
    let io = Io::start();
    let sandbox = Sandbox::with_bundle_status(env!("CARGO_BIN_EXE_cli_bundle_status"));
    let mut j = Journey::new("gpui_onboarding_resume", &sandbox);
    let cli = sandbox.cli_config();
    let held = cli.with_extension("json.held");
    std::fs::rename(&cli, &held).expect("hold the CLI config aside");
    let server = io.handle().block_on(Server::start(&sandbox));
    let notes = release("1.4.0", "The release.", &["What changed."]);
    let mut shell = Shell::open_fresh_on(&io, &sandbox, notes);

    j.step("Exit setup leaves the shell, with a way back");
    let reached = to_cli(&mut shell);
    shell.click("setup-exit");
    let (left, d) = shell.wait(SETTLE, |d| {
        d["setup"].is_null() && painted(d, "setup-required")
    });
    j.guard(
        "from the CLI step, Exit setup shows the shell",
        reached && left && painted(&d, "projects"),
        json!({}),
    );
    j.guard(
        "the empty sidebar says setup is required, and no tour launches without a config",
        painted(&d, "setup-required") && d["tour"]["decided"] == json!(false),
        json!({ "decided": d["tour"]["decided"] }),
    );

    j.step("Setup required. reopens the wizard at its first step");
    shell.click("setup-required");
    let (reopened, d) = shell.wait(SETTLE, |d| step(d) == 1);
    j.guard(
        "the wizard is back, at the name",
        reopened && painted(&d, "setup") && !painted(&d, "projects"),
        json!({ "step": step(&d) }),
    );

    j.step("a relaunch on a config still missing opens setup again");
    let mut shell = shell.reopen(&io, &sandbox);
    let (again, d) = shell.wait(SETTLE, |d| {
        step(d) == 1 && setup(d)["config"] == json!("missing")
    });
    j.guard(
        "the wizard opens on its own at launch",
        again,
        json!({ "step": step(&d), "config": setup(&d)["config"] }),
    );
    j.guard(
        "the tour store from the first launch counts as stored",
        d["tour"]["storedAtLaunch"] == json!(true),
        json!({ "storedAtLaunch": d["tour"]["storedAtLaunch"] }),
    );

    j.step("finishing setup on the relaunch opens the release notes card, not first run");
    let reached = to_cli(&mut shell);
    std::fs::rename(&held, &cli).expect("put the CLI config back");
    let (ready, _) = shell.wait(SETTLE, |d| setup(d)["config"] == json!("ready"));
    shell.click("setup-next");
    let (agents, _) = shell.wait(AGENTS, |d| {
        step(d) == 3 && setup(d)["state"]["installed"] == json!(true)
    });
    shell.click("setup-next");
    let (thoughts, _) = shell.wait(SETTLE, |d| {
        step(d) == 4 && setup(d)["state"]["canSubmit"] == json!(true)
    });
    shell.click("setup-submit");
    let (closed, _) = shell.wait(SETTLE, |d| d["setup"].is_null());
    j.guard(
        "setup runs through to Set up",
        reached && ready && agents && thoughts && closed,
        json!({}),
    );
    let (card, d) = shell.wait(SETTLE, |d| {
        d["tour"]["decided"] == json!(true) && painted(d, "release-notes")
    });
    j.guard(
        "the card opens with this version's notes, since a stored profile is an upgrade",
        card && !painted(&d, "whats-new"),
        json!({ "open": d["tour"]["releaseNotes"]["open"].is_string() }),
    );
    j.guard(
        "and first run waits for Help",
        d["tour"]["firstRun"]["status"] == json!("new") && d["tour"]["active"].is_null(),
        json!({ "firstRun": d["tour"]["firstRun"]["status"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
