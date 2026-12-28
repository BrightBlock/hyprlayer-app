//! Setup on a profile with no CLI config: the wizard replaces the shell, walks name, CLI, agents
//! and thoughts, and writes the config only through the CLI; first run waits for a project. Needs
//! `--features gpui`.

use std::time::Duration;

use gpui::AppContext as _;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap::HelpTour;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_ui::input::focus_ring;

const SETTLE: Duration = Duration::from_secs(30);
/// `ai status` links the seeded agent bundle on its first run.
const AGENTS: Duration = Duration::from_secs(120);

fn setup(d: &Value) -> &Value {
    &d["setup"]
}

fn step(d: &Value) -> u64 {
    d["setup"]["step"].as_u64().unwrap_or(0)
}

fn bytes(path: &std::path::Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

#[test]
fn gpui_onboarding() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.link_agent_bundle();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_onboarding", &sandbox);
    // The CLI runs against no config only through `init_thoughts_repo`; `ai status` would enrol
    // telemetry and reach GitHub, so the seed comes back before the agents step.
    let cli = sandbox.cli_config();
    let held = cli.with_extension("json.held");
    std::fs::rename(&cli, &held).expect("hold the CLI config aside");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("a missing CLI config opens setup in place of the shell");
    let (shown, d) = shell.wait(SETTLE, |d| step(d) == 1 && painted(d, "setup"));
    j.guard(
        "the wizard shows at its first step, over no sidebar or status bar",
        shown
            && setup(&d)["config"] == json!("missing")
            && !painted(&d, "projects")
            && !painted(&d, "status"),
        json!({ "step": step(&d), "config": setup(&d)["config"] }),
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
    let user = io
        .handle()
        .block_on(j.call(&client, Request::DefaultUsername {}))
        .expect("default_username");
    let (prefilled, d) = shell.wait(SETTLE, |d| setup(d)["user"] != json!(""));
    j.guard(
        "the name is prefilled from the server's default",
        prefilled && setup(&d)["user"] == user,
        json!({ "user": setup(&d)["user"] }),
    );
    j.guard(
        "nothing has written the CLI config",
        !cli.exists(),
        json!({ "exists": cli.exists() }),
    );
    let ring = shell.cx.read(|cx| focus_ring("e.g. alice", cx));
    j.guard(
        "the name field takes `TextInput`'s focus border, not gpui-component's ring",
        ring == Some(false),
        json!({ "ring": ring }),
    );

    j.step("Enter in the name continues to the CLI step, which finds the sandbox's CLI");
    shell.key("enter");
    let (cli_step, d) = shell.wait(SETTLE, |d| {
        step(d) == 2 && setup(d)["state"]["loading"] == json!(false)
    });
    j.guard(
        "the CLI step shows the pinned hyprlayer as installed",
        cli_step
            && setup(&d)["state"]["installed"] == json!(true)
            && setup(&d)["canContinue"] == json!(true),
        json!({ "installed": setup(&d)["state"]["installed"] }),
    );
    j.guard(
        "it found the version the sandbox runs",
        setup(&d)["state"]["version"]
            .as_str()
            .is_some_and(|v| sandbox.tool_versions().to_string().contains(v)),
        json!({}),
    );

    j.step("the config appearing mid-setup leaves the wizard up");
    std::fs::rename(&held, &cli).expect("put the CLI config back");
    let seed = bytes(&cli);
    let (ready, d) = shell.wait(SETTLE, |d| setup(d)["config"] == json!("ready"));
    j.guard(
        "the wizard stays at its step once the config reads as ready",
        ready && step(&d) == 2,
        json!({ "step": step(&d), "config": setup(&d)["config"] }),
    );
    j.guard("and wrote nothing to it", bytes(&cli) == seed, json!({}));

    j.step("the agents step reads the shared install");
    shell.click("setup-next");
    // Status and counts are separate reads; `loading` covers only the status.
    let (agents, d) = shell.wait(AGENTS, |d| {
        step(d) == 3
            && setup(d)["state"]["loading"] == json!(false)
            && setup(d)["state"]["platforms"]
                .as_array()
                .is_some_and(|p| p.iter().all(|p| p["counts"].is_array()))
    });
    let platforms = setup(&d)["state"]["platforms"].clone();
    j.guard(
        "Claude Code and Codex agents read as ready, with their counts",
        agents
            && setup(&d)["state"]["installed"] == json!(true)
            && platforms.as_array().is_some_and(|p| {
                p.len() == 2 && p.iter().all(|p| p["installed"] == json!(true) && p["counts"].is_array())
            }),
        json!({ "installed": setup(&d)["state"]["installed"], "platforms": platforms.as_array().map(|p| p.iter().map(|p| &p["id"]).collect::<Vec<_>>()) }),
    );

    j.step("the thoughts step offers a new repo at the default path");
    shell.click("setup-next");
    let (thoughts, d) = shell.wait(SETTLE, |d| {
        step(d) == 4 && setup(d)["state"]["mode"].is_string()
    });
    let default = sandbox.home.join("thoughts");
    j.guard(
        "with no repo there, it proposes creating one",
        thoughts
            && setup(&d)["state"]["mode"] == json!("create")
            && setup(&d)["state"]["create"] == json!(default.display().to_string())
            && setup(&d)["state"]["configured"] == json!(false),
        json!({ "mode": setup(&d)["state"]["mode"], "create": setup(&d)["state"]["create"] }),
    );
    j.guard(
        "Skip and Set up are offered",
        painted(&d, "setup-skip")
            && painted(&d, "setup-submit")
            && setup(&d)["state"]["canSubmit"] == json!(true),
        json!({}),
    );
    let before = bytes(&cli);

    j.step("Set up writes the config through the CLI and closes the wizard");
    let untouched = bytes(&cli) == before;
    shell.click("setup-submit");
    let (closed, d) = shell.wait(SETTLE, |d| d["setup"].is_null());
    j.guard(
        "the CLI config is unchanged from the step's start until Set up",
        untouched,
        json!({}),
    );
    let config = sandbox.read_json(&cli);
    j.guard(
        "the wizard closes once the repo is set up",
        closed && painted(&d, "rail-home"),
        json!({}),
    );
    j.guard(
        "the CLI config now names the user and the thoughts repo",
        config["thoughts"]["user"] == user && default.join(".git").exists(),
        json!({ "user": config["thoughts"]["user"] }),
    );

    j.step(
        "a profile with no projects and no tour store owes first run, which waits for a project",
    );
    let (decided, d) = shell.wait(SETTLE, |d| d["tour"]["decided"] == json!(true));
    j.guard(
        "no tour shows while there are no projects",
        decided
            && d["tour"]["storedAtLaunch"] == json!(false)
            && d["tour"]["firstRunOwed"] == json!(true)
            && d["tour"]["active"].is_null()
            && !painted(&d, "tour-coach"),
        json!({ "firstRunOwed": d["tour"]["firstRunOwed"], "active": d["tour"]["active"] }),
    );

    j.step("an unreadable tour store counts as absent");
    let file = shell.tour_file();
    let mut shell = shell.reopen_after(&io, &sandbox, |_| {
        // The last launch's writer may still be saving; corrupt the file only once it has.
        let _ = (0..100).any(|_| {
            std::fs::read_to_string(&file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .is_some_and(|v| v["firstRunOwed"] == json!(true))
                || {
                    std::thread::sleep(Duration::from_millis(50));
                    false
                }
        });
        std::fs::write(&file, "{not json").expect("corrupt the tour store");
    });
    let (decided, d) = shell.wait(SETTLE, |d| d["tour"]["decided"] == json!(true));
    j.guard(
        "first run is owed again, and still waits",
        decided
            && d["tour"]["storedAtLaunch"] == json!(false)
            && d["tour"]["firstRunOwed"] == json!(true)
            && d["tour"]["active"].is_null(),
        json!({ "firstRunOwed": d["tour"]["firstRunOwed"], "storedAtLaunch": d["tour"]["storedAtLaunch"] }),
    );
    j.guard(
        "the what's-new card stays closed",
        d["tour"]["cardOpen"] == json!(false) && !painted(&d, "whats-new"),
        json!({ "cardOpen": d["tour"]["cardOpen"] }),
    );
    j.guard(
        "the unreadable file is kept aside",
        file.with_extension("json.bad").is_file(),
        json!({}),
    );

    j.step("adding the first project starts first run");
    let notes = sandbox.home.join("notes");
    std::fs::create_dir_all(&notes).expect("create a plain folder");
    std::fs::write(notes.join("notes.md"), "# notes\n").expect("write a note");
    let project = io
        .handle()
        .block_on(j.call(
            &client,
            Request::ImportLocalFolder {
                path: sandbox.as_given(&notes).display().to_string(),
                directory_name: None,
            },
        ))
        .expect("import a project");
    let (started, d) = shell.wait(SETTLE, |d| d["tour"]["active"]["step"] == json!("fr.intro"));
    j.guard(
        "first run opens at its intro, and is no longer owed",
        started
            && project["path"].is_string()
            && d["tour"]["active"]["total"] == json!(9)
            && d["tour"]["firstRunOwed"] == json!(false)
            && painted(&d, "tour-coach"),
        json!({ "active": { "step": d["tour"]["active"]["step"], "index": d["tour"]["active"]["index"], "total": d["tour"]["active"]["total"] } }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
