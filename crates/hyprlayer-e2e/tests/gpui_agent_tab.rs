//! A workstream's Agent tab in the GPUI client: a fresh one starts a chat from its own composer
//! with real typing, one with a live session adopts it, and with the multiplexer's CLI default it
//! opens a terminal agent, whose model and effort the status bar's shared cluster drives. Against
//! `goal_stub`'s claude, and `agent_stub`'s TUI claude for the terminal agent's model and effort.
//! Needs `--features gpui`.
#![cfg(unix)] // windows: the terminal step's PTY echo is a Unix tty's

use std::time::{Duration, Instant};

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::models::PtyLaunchSession;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::tabs::tree::TabSpec;
use hyprlayer_e2e::agent_stub::{
    install, launch_log, set_engine, set_level, type_line, PTY_CLAUDE,
};
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);

/// `describeState`'s tones, as a dot's painted id names them.
const TONES: [&str; 5] = ["working", "ok", "warn", "bad", "idle"];

/// The suffix of the one painted id under `prefix`, which is what the pill drew.
fn drawn(dump: &Value, prefix: &str) -> Option<String> {
    dump["painted"]
        .as_array()?
        .iter()
        .filter_map(|p| p.as_str()?.strip_prefix(prefix))
        .filter_map(|rest| rest.rsplit(':').next())
        .map(str::to_string)
        .next()
}

/// The tone of the tab pill's state dot, from what was painted.
fn dot_tone(dump: &Value) -> Option<String> {
    drawn(dump, "tab-dot:")
}

/// The mode the tab pill's badge drew.
fn mode_badge(dump: &Value) -> Option<String> {
    drawn(dump, "tab-mode:")
}

/// The engine the tab pill's glyph drew.
fn tab_engine(dump: &Value) -> Option<String> {
    drawn(dump, "tab-engine:")
}

/// Every painted id under `prefix`, so one tab's paint is read without another's.
fn under(dump: &Value, prefix: &str) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .filter(|p| p.starts_with(prefix))
        .map(str::to_string)
        .collect()
}

/// The shown workstream's tabs as (kind, key).
fn tabs(dump: &Value) -> Vec<(String, Option<String>)> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .map(|t| {
            (
                t["kind"].as_str().unwrap_or_default().to_string(),
                t["key"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// The unstarted session tab's start composer text.
fn start_text(dump: &Value) -> Option<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["view"]["unstarted"] == true)?["view"]["composer"]["text"]
        .as_str()
        .map(str::to_string)
}

fn poll<T>(within: Duration, mut read: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(found) = read() {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Each user message the stub read from stdin, in order.
fn user_lines(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    let log = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join("stdin.log");
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["type"] == "user")
        .filter_map(|line| line["message"]["content"].as_str().map(str::to_string))
        .collect()
}

fn start(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, input: &str) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            input.into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    io.handle()
        .block_on(j.call(
            client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    session.id
}

fn open(shell: &mut Shell, ws: &str) -> bool {
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

/// The probe's live catalog, whose default is Opus as claude's is: Haiku offers three tiers and
/// Opus none below medium.
const MODELS: &str = r#"[
{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)","supportedEffortLevels":["medium","high","xhigh","max"]},
{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","displayName":"Sonnet","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"haiku","resolvedModel":"claude-haiku-5-5","displayName":"Haiku","supportedEffortLevels":["low","medium","high"]}
]"#;

/// `a` ends at or left of where `b` starts.
fn left_of(a: Option<gpui::Bounds<gpui::Pixels>>, b: Option<gpui::Bounds<gpui::Pixels>>) -> bool {
    a.zip(b).is_some_and(|(a, b)| a.right() <= b.left())
}

fn edges(b: Option<gpui::Bounds<gpui::Pixels>>) -> Value {
    b.map_or(Value::Null, |b| {
        json!([f32::from(b.left()), f32::from(b.right())])
    })
}

#[test]
fn gpui_agent_tab() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_agent_tab", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = |j: &mut Journey, title: &str, alias: &str| {
        let view = io
            .handle()
            .block_on(create_workstream(j, &client, &project, title));
        let id = text(&view, "/item/id");
        j.alias(&id, alias);
        id
    };
    let fresh = created(&mut j, "Fresh chat", "$WS_FRESH");
    let busy = created(&mut j, "Has a session", "$WS_BUSY");
    let live = start(&io, &mut j, &client, &busy, "E2E_EARLIER");
    j.alias(&live, "$LIVE_SESSION");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);

    j.step(
        "a fresh workstream's Agent tab takes typing and Enter with no click, and starts a chat",
    );
    let shown = open(&mut shell, &fresh);
    let (composer, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.type_text("E2E_FIRST hello");
    let typed = start_text(&shell.dump()).as_deref() == Some("E2E_FIRST hello");
    shell.key("enter");
    let (keyed, d) = shell.wait(START, |d| {
        tabs(d)
            .iter()
            .any(|(kind, key)| kind == "session" && key.is_some())
    });
    let session = tabs(&d)
        .into_iter()
        .find_map(|(kind, key)| key.filter(|_| kind == "session"))
        .unwrap_or_default();
    j.alias(&session, "$STARTED_SESSION");
    let lines = poll(START, || {
        Some(user_lines(&sandbox, &session)).filter(|l| !l.is_empty())
    })
    .unwrap_or_default();
    j.guard(
        "the tab's composer shows, takes the typed text, and Enter starts a session it then holds",
        shown && composer && typed && keyed,
        json!({ "composer": composer, "typed": typed, "tabs": tabs(&d).len() }),
    );
    j.guard(
        "the harness reads the first message once",
        lines == ["E2E_FIRST hello"],
        json!({ "lines": lines }),
    );
    let (attached, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == session.as_str() && d["session"]["link"] == "attached"
    });
    shell.type_text("E2E_SECOND");
    let refocused = shell.dump()["session"]["composer"]["text"] == "E2E_SECOND";
    j.guard(
        "the started session's composer then takes typing, still with no click",
        attached && refocused,
        json!({ "attached": attached, "refocused": refocused }),
    );

    j.step("Escape closes an open drawer while the composer holds focus, as `useEscape` does");
    let window = shell.bounds().size;
    shell.resize(1180.0, 620.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    let (compact, _) = shell.wait(SETTLE, |d| d["shell"]["compact"] == true);
    // Only compact does the button open a drawer; otherwise it would collapse the sidebar.
    let (drawered, gone, d) = match compact {
        true => {
            shell.click("titlebar-sidebar");
            let (open, _) = shell.wait(SETTLE, |d| d["shell"]["drawer"] == json!("project"));
            shell.key("escape");
            let (shut, d) = shell.wait(SETTLE, |d| d["shell"]["drawer"].is_null());
            (open, shut, d)
        }
        false => (false, false, shell.dump()),
    };
    shell.chord("view.zoomReset");
    shell.resize(f32::from(window.width), f32::from(window.height));
    j.guard(
        "the drawer closes though the focused composer takes Escape for its own turn",
        compact && drawered && gone,
        json!({ "drawer": d["shell"]["drawer"], "composer": d["session"]["composer"]["text"] }),
    );

    j.step("a workstream with a live session adopts it as its tab, not a fresh composer");
    let shown = open(&mut shell, &busy);
    let (adopted, d) = shell.wait(SETTLE, |d| {
        tabs(d) == [("session".to_string(), Some(live.clone()))]
            && d["session"]["id"] == live.as_str()
    });
    j.guard(
        "its one tab is the live session's",
        shown && adopted,
        json!({ "tabs": tabs(&d).len() }),
    );
    // `SessionTabDot`: the tone is the session's own, so the guard names what was painted.
    let (dotted, d) = shell.wait(SETTLE, |d| dot_tone(d).is_some());
    j.guard(
        "the adopted tab's pill carries its session's state dot",
        dotted && dot_tone(&d).is_some_and(|t| TONES.contains(&t.as_str())),
        json!({ "tone": dot_tone(&d) }),
    );

    j.step("closing the adopted tab only detaches: the session keeps running on the server");
    // `tab.close` keeps a workstream's last tab, so another opens first.
    let (_, added) = shell.chord("tab.new");
    let (_, back) = shell.chord("tab.next");
    let shown = shell.dump()["session"]["id"] == live.as_str();
    let (_, closing) = shell.chord("tab.close");
    let handled = added && back && shown && closing;
    let (closed, _) = shell.wait(SETTLE, |d| {
        !tabs(d)
            .iter()
            .any(|(_, key)| key.as_deref() == Some(live.as_str()))
    });
    // A detach sends nothing, so give a wrong kill time to land before reading.
    std::thread::sleep(Duration::from_secs(2));
    let running = io
        .handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == live && a.session.ended_at.is_none());
    j.guard(
        "tab.close removes the tab, and the server still runs the session",
        handled && closed && running,
        json!({ "handled": handled, "closed": closed, "running": running }),
    );

    j.step("an unstarted tab's mode tile picks the stage its first send starts in, and its goal button opens the goal sheet with the draft");
    let research = created(&mut j, "Research chat", "$WS_RESEARCH");
    let shown = open(&mut shell, &research);
    shell.wait(SETTLE, |d| painted(d, "composer:mode"));
    let picked = shell.click("composer:mode")
        && shell
            .wait(SETTLE, |d| painted(d, "composer:mode:research"))
            .0
        && shell.click("composer:mode:research");
    // `SessionTabIcon`: an unstarted tab badges its own composer's mode, not the workstream's.
    let (badged, d) = shell.wait(SETTLE, |d| mode_badge(d).as_deref() == Some("research"));
    j.guard(
        "its pill's mode badge follows the composer",
        picked && badged,
        json!({ "badge": mode_badge(&d) }),
    );
    shell.type_text("Map the auth flow");
    let goal = shell.click("composer:goal");
    let (sheet, d) = shell.wait(SETTLE, |d| tabs(d).iter().any(|(kind, _)| kind == "goal"));
    let goal_key = tabs(&d)
        .into_iter()
        .find_map(|(kind, key)| key.filter(|_| kind == "goal"))
        .unwrap_or_default();
    let request: Value = serde_json::from_str(&goal_key).unwrap_or_default();
    j.guard(
        "the goal tab carries the draft and a new research session as its target",
        shown
            && goal
            && sheet
            && request["source"] == "composer"
            && request["text"] == "Map the auth flow"
            && request["target"]["kind"] == "new_session"
            && request["target"]["stage"] == "research",
        json!({ "source": request["source"], "text": request["text"], "target": request["target"] }),
    );
    let (_, closed) = shell.chord("tab.close");
    shell.type_text("Map the auth flow");
    shell.key("enter");
    let (keyed, d) = shell.wait(START, |d| {
        tabs(d)
            .iter()
            .any(|(kind, key)| kind == "session" && key.is_some())
    });
    let started = tabs(&d)
        .into_iter()
        .find_map(|(kind, key)| key.filter(|_| kind == "session"))
        .unwrap_or_default();
    j.alias(&started, "$RESEARCH_SESSION");
    let stage = io
        .handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions")
        .into_iter()
        .find(|a| a.session.id == started)
        .map(|a| a.session.stage);
    j.guard(
        "Enter starts the session in the picked stage",
        picked && closed && keyed && stage == Some(Stage::Research),
        json!({ "picked": picked, "stage": stage.map(|s| s.as_str()) }),
    );

    j.step("clear context asks, ends the session, and leaves the tab unstarted with its composer focused");
    shell.wait(SETTLE, |d| {
        d["session"]["id"] == started.as_str() && d["session"]["link"] == "attached"
    });
    let asked = shell.click("composer:clear")
        && shell
            .wait(SETTLE, |d| painted(d, "clear-context-confirm"))
            .0;
    let confirmed = shell.click("clear-context-confirm");
    let (unbound, _) = shell.wait(SETTLE, |d| {
        tabs(d) == [("session".to_string(), None)] && start_text(d).is_some()
    });
    let ended = poll(SETTLE, || {
        let live = io
            .handle()
            .block_on(client.list_active_sessions())
            .unwrap_or_default();
        (!live.iter().any(|a| a.session.id == started)).then_some(())
    })
    .is_some();
    shell.type_text("Start over");
    let typed = start_text(&shell.dump()).as_deref() == Some("Start over");
    j.guard(
        "the confirm ends the session, the tab holds none, and its composer takes typing",
        asked && confirmed && unbound && ended && typed,
        json!({ "asked": asked, "unbound": unbound, "ended": ended, "typed": typed }),
    );

    j.step("a second Enter while the first starts adds nothing, and a harness that dies at once still binds the tab");
    let crash = created(&mut j, "Crash chat", "$WS_CRASH");
    goal_stub::control(&sandbox, "crash", "");
    let shown = open(&mut shell, &crash);
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.type_text("E2E_CRASH");
    shell.key("enter");
    shell.key("enter");
    let (bound, d) = shell.wait(START, |d| {
        tabs(d)
            .iter()
            .any(|(kind, key)| kind == "session" && key.is_some())
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "user"))
    });
    let key = tabs(&d)
        .into_iter()
        .find_map(|(kind, key)| key.filter(|_| kind == "session"))
        .unwrap_or_default();
    j.alias(&key, "$CRASH_SESSION");
    let sessions = io
        .handle()
        .block_on(client.list_sessions(crash.clone()))
        .expect("list_sessions");
    goal_stub::clear(&sandbox, "crash");
    j.guard(
        "one session, the tab holds it, and its transcript shows the sent message",
        shown && bound && sessions.len() == 1 && sessions[0].id == key,
        json!({ "bound": bound, "sessions": sessions.len() }),
    );

    j.step("with the multiplexer's CLI default, a fresh Agent tab and a new tab open claude's terminal agent");
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    settings.multiplexer.enabled = true;
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
    let cli = created(&mut j, "CLI default", "$WS_CLI");
    let shown = open(&mut shell, &cli);
    let agent = |d: &Value, n: usize| {
        let t = tabs(d);
        t.len() == n
            && t.iter().all(|(kind, key)| {
                kind == "terminal"
                    && key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("agent:claude-code"))
            })
    };
    let (seeded, _) = shell.wait(SETTLE, |d| agent(d, 1));
    // A focused terminal consumes Ctrl+T on Linux, as xterm does in Tauri.
    let requested = if cfg!(target_os = "macos") {
        shell.chord("tab.new").1
    } else {
        shell.click("tab-new:1")
    };
    let (added, d) = shell.wait(SETTLE, |d| agent(d, 2));
    j.guard(
        "both tabs are claude-code terminal agents",
        shown && seeded && requested && added,
        json!({ "tabs": tabs(&d).iter().map(|(k, _)| k.clone()).collect::<Vec<_>>() }),
    );
    // `EngineGlyph` and `PtyTabDot`: the glyph is the engine's, and an unlaunched agent reads idle.
    j.guard(
        "a PTY agent tab draws its engine's glyph and a state dot",
        tab_engine(&d).as_deref() == Some("claude-code")
            && dot_tone(&d).is_some_and(|t| TONES.contains(&t.as_str())),
        json!({ "engine": tab_engine(&d), "tone": dot_tone(&d) }),
    );

    j.step("the status bar's permission pill relaunches the focused terminal agent in bypass");
    // Unhooked, as with agent control off, the pill is the engine's bypass toggle.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Off));
    let toggled = created(&mut j, "Bypass toggle", "$WS_BYPASS");
    let shown = open(&mut shell, &toggled);
    let argv = sandbox.root.join("goal-control").join("argv.log");
    let launches = || {
        std::fs::read_to_string(&argv)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let (pill, d) = shell.wait(START, |d| {
        d["extras"]["pty"]["permission"] == "default"
            && d["extras"]["pty"]["terminal"].is_string()
            && painted(d, "status:permission")
    });
    let before = launches().len();
    let terminal = d["extras"]["pty"]["terminal"].clone();
    let menu = shell.click("status:permission")
        && shell
            .wait(SETTLE, |d| {
                painted(d, "status:permission:bypassPermissions")
            })
            .0;
    let picked = shell.click("status:permission:bypassPermissions");
    let relaunched = poll(START, || {
        let lines = launches();
        (lines.len() > before
            && lines
                .last()
                .is_some_and(|l| l.contains("--dangerously-skip-permissions")))
        .then_some(())
    })
    .is_some();
    let (bypassed, d) = shell.wait(SETTLE, |d| {
        d["extras"]["pty"]["permission"] == "bypassPermissions"
            && d["extras"]["pty"]["terminal"].is_string()
            && d["extras"]["pty"]["terminal"] != terminal
    });
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Read));
    j.guard(
        "Bypass closes the agent's PTY and launches claude again with the bypass flag",
        shown && pill && menu && picked && relaunched && bypassed,
        json!({ "relaunched": relaunched, "permission": d["extras"]["pty"]["permission"], "choices": d["extras"]["pty"]["choices"] }),
    );

    j.step("a workstream with a running PTY agent attaches it, and does not launch another");
    let running = created(&mut j, "Running CLI", "$WS_PTY");
    let (launched, stream, _events) = io
        .handle()
        .block_on(client.pty_launch_stream(
            running.clone(),
            "claude-code".into(),
            PtyLaunchSession::default(),
            80,
            24,
        ))
        .expect("pty_launch");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    let terminal = launched.terminal_id;
    j.alias(&terminal, "$PTY_AGENT");
    let listed = io
        .handle()
        .block_on(client.list_pty_agents(Some(running.clone())))
        .expect("list_pty_agents");
    let shown = open(&mut shell, &running);
    let attach = format!("attach@{terminal}");
    // An `attach@` key names no engine, so a glyph here came from the listed PTY agent row.
    let (attached, d) = shell.wait(SETTLE, |d| {
        tabs(d) == [("terminal".to_string(), Some(attach.clone()))]
            && tab_engine(d).as_deref() == Some("claude-code")
    });
    let after = io
        .handle()
        .block_on(client.list_pty_agents(Some(running.clone())))
        .expect("list_pty_agents");
    j.guard(
        "its one tab attaches the running PTY, which stays the workstream's only one",
        shown && attached && listed.len() == 1 && after.len() == 1,
        json!({
            "tabs": tabs(&d).len(),
            "listed": listed.len(),
            "after": after.len(),
            "engine": tab_engine(&d),
        }),
    );

    // `isTerminalShell` comes first in Tauri, so a shell tab stays one however its key reads.
    let shell_key = format!("shell@{terminal}");
    let spec = TabSpec {
        kind: "terminal".into(),
        key: Some(shell_key.clone()),
        title: "Shell".into(),
        ..Default::default()
    };
    let (ws_pty, keyed) = (running.clone(), shell_key.clone());
    let tab_id = shell
        .nav(move |n, _, cx| n.open_tab(&ws_pty, spec, cx))
        .unwrap_or_default();
    let (added, d) = shell.wait(SETTLE, |d| {
        tabs(d)
            .iter()
            .any(|(kind, key)| kind == "terminal" && key.as_deref() == Some(keyed.as_str()))
    });
    let glyphs = under(&d, &format!("tab-engine:{tab_id}:"));
    let dots = under(&d, &format!("tab-dot:1:{tab_id}:"));
    j.guard(
        "a shell tab whose key names that PTY draws no engine glyph and takes no dot",
        added && glyphs.is_empty() && dots.is_empty(),
        json!({ "glyphs": glyphs, "dots": dots }),
    );

    j.step("a closed adopted tab stays closed after a relaunch");
    // The tab state reaches disk on the io thread.
    std::thread::sleep(Duration::from_secs(1));
    let mut shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = open(&mut shell, &busy);
    let (seeded, d) = shell.wait(SETTLE, |d| painted(d, "pane:1"));
    let readopted = tabs(&d)
        .iter()
        .any(|(_, key)| key.as_deref() == Some(live.as_str()));
    let running = io
        .handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == live);
    j.guard(
        "the workstream opens without the session its closed tab held, which still runs",
        shown && seeded && !readopted && running,
        json!({ "seeded": seeded, "readopted": readopted, "running": running }),
    );

    j.step("a terminal agent's model and effort go through the status bar's shared cluster, on its model's tiers");
    let tui = install(&sandbox, "pty-claude", PTY_CLAUDE);
    io.handle().block_on(set_engine(
        &mut j,
        &client,
        "claude-code",
        &tui,
        &["--stub-tui", "--stub-silent-switch"],
    ));
    goal_stub::control(&sandbox, "models", MODELS);
    let _ = io.handle().block_on(client.redetect_binaries());
    // Full: the bar drives the agent only when the server may type into it.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let tiers = created(&mut j, "Model tiers", "$WS_TIERS");
    let shown = open(&mut shell, &tiers);
    let (launched, d) = shell.wait(START, |d| d["extras"]["pty"]["terminal"].is_string());
    let terminal = text(&d, "/extras/pty/terminal");
    j.alias(&terminal, "$TIERS_TERMINAL");
    // Typed once its hooks run, so the line reaches the TUI; its statusLine reports Haiku 5.5 at low.
    let hooks = launch_log(&sandbox, &terminal).join("hooks.log");
    poll(START, || hooks.exists().then_some(()));
    io.handle()
        .block_on(type_line(&client, &terminal, "status"));
    let (reported, d) = shell.wait(START, |d| {
        d["extras"]["pty"]["model"] == "claude-haiku-5-5"
            && d["extras"]["pty"]["efforts"] == json!(["low", "medium", "high"])
    });
    let ids = [
        "status:permission",
        "status:model",
        "status:effort",
        "status:restart",
    ];
    let (shared, _) = shell.wait(SETTLE, |d| ids.iter().all(|id| painted(d, id)));
    let own = ["pty-permission", "pty-model", "pty-effort", "pty-restart"]
        .iter()
        .any(|id| painted(&shell.dump(), id));
    let menu =
        shell.click("status:effort") && shell.wait(SETTLE, |d| painted(d, "status:effort:high")).0;
    let rows: Vec<&str> = ["low", "medium", "high", "xhigh", "max", "ultracode"]
        .into_iter()
        .filter(|k| painted(&shell.dump(), &format!("status:effort:{k}")))
        .collect();
    shell.key("escape");
    let bar = [
        "status:model",
        "status:effort",
        "status:restart",
        "scripts-button",
    ]
    .map(|id| shell.bounds_of(id));
    j.guard(
        "the bar draws the agent's controls with the chat cluster's ids, and its effort menu lists Haiku's three tiers",
        shown && launched && reported && shared && !own && menu && rows == ["low", "medium", "high"],
        json!({ "pty": d["extras"]["pty"], "shared": shared, "own": own, "rows": rows }),
    );
    j.guard(
        "model, effort, restart and the scripts button sit side by side",
        bar.windows(2).all(|w| left_of(w[0], w[1])),
        json!({ "bar": bar.map(edges) }),
    );

    j.step("a model pick claude can't confirm relaunches on it, dropping an effort the model doesn't offer");
    let picked = shell.click("status:model")
        && shell
            .wait(SETTLE, |d| painted(d, "status:model:claude:opus"))
            .0
        && shell.click("status:model:claude:opus");
    let (relaunched, d) = shell.wait(START, |d| {
        d["extras"]["pty"]["terminal"].is_string()
            && d["extras"]["pty"]["terminal"] != terminal.as_str()
    });
    let again = text(&d, "/extras/pty/terminal");
    j.alias(&again, "$TIERS_RELAUNCH");
    let argv_file = launch_log(&sandbox, &again).join("argv");
    let argv = poll(START, || {
        let argv = std::fs::read_to_string(&argv_file).ok()?;
        Some(argv.lines().map(str::to_string).collect::<Vec<_>>()).filter(|a| !a.is_empty())
    })
    .unwrap_or_default();
    let model = argv.windows(2).any(|w| w == ["--model", "claude-opus-5-5"]);
    let effort = argv.iter().any(|a| a == "--effort");
    j.guard(
        "the relaunch runs Opus with no --effort, since Opus offers no low",
        picked && relaunched && model && !effort,
        json!({ "picked": picked, "relaunched": relaunched, "model": model, "effort": effort }),
    );
    goal_stub::clear(&sandbox, "models");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Read));

    shell.quit();
    j.finish();
}
