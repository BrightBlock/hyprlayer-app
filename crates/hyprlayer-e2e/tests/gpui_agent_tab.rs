//! A workstream's Agent tab in the GPUI client: a fresh one starts a chat from its own composer
//! with real typing, one with an agent-spawned session adopts it, and with the multiplexer's CLI default it
//! opens a terminal agent, whose model and effort the status bar's shared cluster drives. Against
//! `goal_stub`'s claude, and `agent_stub`'s TUI claude for the terminal agent's model and effort.
//! Needs `--features gpui`.

use std::path::Path;
use std::time::{Duration, Instant};

use hyprlayer_core::models::{
    AgentControlLevel, AgentStatusReport, LogCursor, PtyAgentContext, PtyAgentState,
    PtyLaunchSession,
};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::tabs::tree::TabSpec;
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, PTY_CODEX, agent_env, env_var, install, launch_log, set_engine,
    set_level, tool_text, type_line, update_settings,
};
use hyprlayer_e2e::desktop::{Shell, notified, notified_since, painted, sidebar_line};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, keystrokes, text};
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

/// The first pane's shown tab, from the dump.
fn shown_tab(dump: &Value) -> Option<&Value> {
    let pane = &dump["shell"]["tabs"]["panes"][0];
    pane["tabs"]
        .as_array()?
        .iter()
        .find(|t| t["id"] == pane["active"])
}

/// The shown tab's dot, as its tone and whether it pulses.
fn shown_dot(dump: &Value) -> (Option<String>, bool) {
    let dot = shown_tab(dump).map(|t| &t["dot"]);
    (
        dot.and_then(|d| d["tone"].as_str()).map(str::to_string),
        dot.is_some_and(|d| d["pulse"] == true),
    )
}

/// Whether the shown terminal's screen has a row containing `text`.
fn screen_has(dump: &Value, text: &str) -> bool {
    shown_tab(dump)
        .and_then(|t| t["view"]["screen"].as_array())
        .is_some_and(|rows| {
            rows.iter()
                .any(|r| r.as_str().is_some_and(|r| r.contains(text)))
        })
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
/// The unstarted composer's docs as their role, a `?` marking a suggestion; paths stay out of the
/// journey's evidence, which a sandbox path would make unstable.
fn start_docs(dump: &Value) -> Vec<String> {
    start_view(dump)
        .map(|view| {
            (view["composer"]["docs"].as_array().into_iter().flatten())
                .map(|doc| match doc["suggested"] == true {
                    true => format!("{}?", doc["role"].as_str().unwrap_or_default()),
                    false => doc["role"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// How many attachments the unstarted composer stages.
fn start_attachments(dump: &Value) -> usize {
    start_view(dump).map_or(0, |view| {
        view["composer"]["attachments"]
            .as_array()
            .map_or(0, Vec::len)
    })
}

/// Every pane's shown tab, the only ones a frame draws.
fn active_tabs(dump: &Value) -> Vec<&Value> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|pane| {
        (pane["tabs"].as_array().into_iter().flatten()).filter(|t| t["id"] == pane["active"])
    })
    .collect()
}

/// The shown unstarted tab's view dump; a tab out of sight draws nothing.
fn start_view(dump: &Value) -> Option<&Value> {
    (active_tabs(dump).into_iter())
        .find(|t| t["view"]["unstarted"] == true)
        .map(|t| &t["view"])
}

/// The shown tab's id, so a later step can come back to it.
fn active_tab(dump: &Value) -> Value {
    active_tabs(dump)
        .first()
        .map_or(Value::Null, |t| t["id"].clone())
}

/// Shows the first tab `keep` names, by its pill; whether one matched and took the click.
fn select_tab(shell: &mut Shell, keep: impl Fn(&Value) -> bool) -> bool {
    let dump = shell.dump();
    let id = (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|pane| pane["tabs"].as_array().into_iter().flatten())
    .find(|t| keep(t))
    .and_then(|t| t["id"].as_u64());
    id.is_some_and(|id| shell.click(&format!("tab:1:{id}")))
}

fn start_text(dump: &Value) -> Option<String> {
    start_view(dump)?["composer"]["text"]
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
    start_with(io, j, client, ws, Stage::General, input, Vec::new())
}

/// A child `parent` spawns through `spawn_agent` into its own workstream.
fn spawn_child(io: &Io, sandbox: &Sandbox, parent: &str) -> String {
    let deadline = Instant::now() + SETTLE;
    while env_var(&agent_env(sandbox, parent), "HYPRLAYER_AGENT_TOKEN").is_empty()
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    io.handle().block_on(async {
        let mut mcp = McpDriver::start(&agent_env(sandbox, parent), false);
        mcp.initialize("2025-06-18").await;
        let args = json!({ "prompt": "E2E_CHILD", "title": "Child" });
        let spawned = mcp.call("spawn_agent", args).await;
        let spawned: Value = serde_json::from_str(&tool_text(&spawned)).unwrap_or_default();
        text(&spawned, "/sessionId")
    })
}

fn start_with(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    stage: Stage,
    input: &str,
    docs: Vec<String>,
) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            stage,
            input.into(),
            docs,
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

fn failed_start(d: &Value) -> Option<String> {
    d["painted"].as_array()?.iter().find_map(|p| {
        let id = p.as_str()?.strip_prefix("auth:")?.strip_suffix(":retry")?;
        Some(id.to_string())
    })
}

/// A turn that writes `path`, the signal `useMostRecentDoc` reads a suggestion from.
fn wrote(path: &str) -> String {
    [
        json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu-doc", "name": "Write",
                "input": { "file_path": path, "content": "# notes\n" },
            }]},
            "session_id": "{sid}",
        }),
        json!({
            "type": "user",
            "message": { "role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu-doc", "content": "written",
            }]},
            "session_id": "{sid}",
        }),
    ]
    .map(|line| line.to_string())
    .join("\n")
}

fn report_context(io: &Io, client: &RpcClient, sandbox: &Sandbox, terminal: &str, percent: u32) {
    let token = poll(START, || {
        let env = agent_env(sandbox, terminal);
        Some(env_var(&env, "HYPRLAYER_AGENT_TOKEN").to_string()).filter(|t| !t.is_empty())
    })
    .expect("the agent's token");
    let report = AgentStatusReport {
        model: Some("claude-haiku-5-5".into()),
        effort: Some("low".into()),
        context: Some(PtyAgentContext {
            tokens: 461_035,
            window: 1_048_576,
            percent: Some(percent),
        }),
        ..AgentStatusReport::default()
    };
    io.handle()
        .block_on(client.report_agent_status(token, report))
        .expect("report_agent_status");
}

fn percent_alone(shell: &mut Shell, percent: u32) -> (bool, Value) {
    let context = |d: &Value| d["shell"]["controls"]["context"].clone();
    let (metered, d) = shell.wait(SETTLE, |d| {
        painted(d, "status:ctx") && context(d)["percent"] == json!(percent)
    });
    let tips = shell.hover_tips("status:ctx");
    shell.click("status:ctx");
    shell.next_frames(1);
    let after = shell.dump();
    let opened =
        painted(&after, "status:ctx:popover") || after["shell"]["controls"]["open"] != Value::Null;
    let alone = metered
        && tips == [format!("Context {percent}%")]
        && !opened
        && context(&d)["detail"].is_null();
    (
        alone,
        json!({ "context": context(&d), "tips": tips, "opened": opened }),
    )
}

fn open_engine(
    j: &mut Journey,
    shell: &mut Shell,
    io: &Io,
    client: &RpcClient,
    engine: &str,
    tui: &std::path::Path,
) -> String {
    io.handle()
        .block_on(set_engine(j, client, engine, tui, &[]));
    let row = format!("menu:new-agent:{engine}");
    let chosen =
        shell.click("tab-new:1") && shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row);
    let (launched, d) = shell.wait(START, |d| {
        d["extras"]["pty"]["engine"] == engine && d["extras"]["pty"]["terminal"].is_string()
    });
    assert!(chosen && launched, "{engine} opens: {}", d["extras"]["pty"]);
    text(&d, "/extras/pty/terminal")
}

/// Picks `mode` from the composer's mode tile.
fn pick_mode(shell: &mut Shell, mode: &str) -> bool {
    let row = format!("composer:mode:{mode}");
    shell.click("composer:mode") && shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

/// The paths a session's first user message named under "Relevant documents", in order.
fn relevant_docs(io: &Io, client: &RpcClient, session: &str) -> Vec<String> {
    io.handle()
        .block_on(client.list_session_turns(session.to_string(), LogCursor::Tail, 200))
        .map(|page| page.entries)
        .unwrap_or_default()
        .iter()
        .find_map(|row| match &row.event {
            SessionEvent::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
        .split("\n\nRelevant documents:\n")
        .nth(1)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("- ").map(str::to_string))
        .collect()
}

#[test]
fn gpui_agent_tab() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let claude = goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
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
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let parent = start(&io, &mut j, &client, &busy, "E2E_EARLIER");
    j.alias(&parent, "$PARENT_SESSION");
    let live = spawn_child(&io, &sandbox, &parent);
    j.alias(&live, "$LIVE_SESSION");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Read));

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

    j.step("in a pane beside another at 1180 wide, a chat's draft keeps the box's width and its buttons stay inside");
    let window = shell.bounds().size;
    shell.resize(1180.0, 800.0);
    shell.chord("tab.toggleSplit");
    let (split, _) = shell.wait(SETTLE, |d| {
        active_tabs(d).len() == 2 && start_view(d).is_some()
    });
    shell.type_text("E2E_BESIDE");
    shell.key("enter");
    let (started, _) = shell.wait(SETTLE, |d| {
        active_tabs(d).len() == 2 && start_view(d).is_none() && painted(d, "composer:clear")
    });
    shell.type_text("Add the price filter to the sidebar and keep the range on reload");
    let [field, input] = ["composer:box", "composer:input"].map(|id| shell.bounds_of(id));
    let buttons = [
        "composer:mode",
        "composer:goal",
        "composer:clear",
        "composer:attach",
        "composer:send",
    ]
    .map(|id| shell.bounds_of(id));
    let roomy = field
        .zip(input)
        .is_some_and(|(field, input)| input.size.width * 2.0 > field.size.width);
    let inside = field.is_some_and(|field| {
        (buttons.iter())
            .all(|b| b.is_some_and(|b| b.left() >= field.left() && b.right() <= field.right()))
    });
    shell.resize(f32::from(window.width), f32::from(window.height));
    j.guard(
        "the draft has over half the box, and every button ends within it",
        split && started && roomy && inside,
        json!({ "split": split, "started": started, "roomy": roomy, "inside": inside }),
    );

    j.step("Escape closes an open drawer while the composer holds focus, as `useEscape` does");
    let window = shell.bounds().size;
    shell.resize(1180.0, 620.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    let (compact, _) = shell.wait(SETTLE, |d| d["shell"]["compact"] == true);
    let (drawered, gone, d) = match compact {
        true => {
            shell.chord("view.toggleProjectSidebar");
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

    j.step("a workstream with an agent-spawned session adopts it as its tab, not the user's own session or a fresh composer");
    let shown = open(&mut shell, &busy);
    let (adopted, d) = shell.wait(SETTLE, |d| {
        tabs(d) == [("session".to_string(), Some(live.clone()))]
            && d["session"]["id"] == live.as_str()
    });
    j.guard(
        "its one tab is the spawned session's",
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

    j.step(
        "closing the adopted tab only detaches: the spawned session keeps running on the server",
    );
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
    // `ShellTab.mode`: the tab keeps its pick across a relaunch. Its state reaches disk on the io thread.
    std::thread::sleep(Duration::from_secs(1));
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let reopened = open(&mut shell, &research);
    let (kept, d) = shell.wait(SETTLE, |d| {
        painted(d, "composer:mode") && mode_badge(d).as_deref() == Some("research")
    });
    j.guard(
        "a relaunch reopens the unstarted tab in the mode it picked",
        reopened && kept,
        json!({ "badge": mode_badge(&d) }),
    );
    // `MenuPanel`: the keys start on the checked mode, walk without wrapping, and Escape gives
    // typing back to the composer.
    let cursor =
        |d: &Value| start_view(d).map_or(Value::Null, |v| v["composer"]["modeCursor"].clone());
    let opened = shell.click("composer:mode")
        && shell
            .wait(SETTLE, |d| painted(d, "composer:mode:research"))
            .0;
    let mut walk = vec![cursor(&shell.dump())];
    for key in ["down", "down", "down", "down", "end", "home", "up"] {
        shell.key(key);
        walk.push(cursor(&shell.dump()));
    }
    shell.key("escape");
    let (dismissed, _) = shell.wait(SETTLE, |d| !painted(d, "composer:mode:research"));
    shell.type_text("E2E_KEYS");
    let typed = start_text(&shell.dump());
    shell.clear_field();
    let entered = shell.click("composer:mode")
        && shell
            .wait(SETTLE, |d| painted(d, "composer:mode:research"))
            .0
        && shell.key("down")
        && shell.key("enter");
    let (planned, _) = shell.wait(SETTLE, |d| mode_badge(d).as_deref() == Some("plan"));
    let back = shell.click("composer:mode")
        && shell.wait(SETTLE, |d| painted(d, "composer:mode:plan")).0
        && shell.key("up")
        && shell.key("enter");
    let (restored, _) = shell.wait(SETTLE, |d| mode_badge(d).as_deref() == Some("research"));
    let expected = json!([
        "composer:mode:research",
        "composer:mode:plan",
        "composer:mode:implement",
        "composer:mode:validate",
        "composer:mode:validate",
        "composer:mode:validate",
        "composer:mode:general",
        "composer:mode:general",
    ]);
    j.guard(
        "the mode menu's keys start on the checked mode, Enter picks, and Escape leaves typing in the composer",
        opened
            && json!(walk) == expected
            && dismissed
            && typed.as_deref() == Some("E2E_KEYS")
            && entered
            && planned
            && back
            && restored,
        json!({ "walk": walk, "typed": typed, "planned": planned, "restored": restored }),
    );
    j.step("shift-tab on an unstarted tab steps its mode one stage a press, wraps, and leaves typing in the composer");
    let mut stepped = Vec::new();
    let mut handled = true;
    for _ in 0..5 {
        handled &= shell.chord("ws.cycleStage").1;
        let d = shell.dump();
        let icon = start_view(&d).map(|v| v["composer"]["stage"].clone());
        stepped.push((mode_badge(&d), icon));
    }
    shell.type_text("E2E_CYCLE");
    let kept = start_text(&shell.dump());
    shell.clear_field();
    let (written, d) = shell.wait(SETTLE, |d| d["shell"]["workstream"]["stage"] == "research");
    j.guard(
        "five presses from research go plan, implement, validate, general, research on the pill's badge and the composer, each handled, with the composer still taking typing and the workstream's stage settling on the last",
        handled
            && stepped
                == ["plan", "implement", "validate", "general", "research"]
                    .map(|s| (Some(s.to_string()), Some(json!(s))))
            && kept.as_deref() == Some("E2E_CYCLE")
            && written,
        json!({ "handled": handled, "badges": stepped, "typed": kept, "stage": d["shell"]["workstream"]["stage"] }),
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
    let (kept, _) = shell.wait(SETTLE, |d| {
        start_text(d).as_deref() == Some("Map the auth flow")
    });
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
        picked && closed && kept && keyed && stage == Some(Stage::Research),
        json!({ "picked": picked, "stage": stage.map(|s| s.as_str()) }),
    );

    j.step("a started chat's mode tile names its mode on hover and opens its menu read-only");
    shell.wait(SETTLE, |d| {
        d["session"]["id"] == started.as_str() && d["session"]["link"] == "attached"
    });
    let tips = shell.hover_tips("composer:mode");
    let opened = shell.click("composer:mode")
        && shell.wait(SETTLE, |d| painted(d, "composer:mode:locked")).0;
    let tried = shell.click("composer:mode:plan");
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "composer:mode:locked"));
    let badge = mode_badge(&shell.dump());
    j.guard(
        "the tooltip names Research and its rules, the menu says the mode is fixed, and a greyed row changes nothing",
        tips == ["Research. Maps how the code works today into a research doc. Edits files; asks before commands; never pushes"]
            && opened
            && tried
            && badge.as_deref() == Some("research"),
        json!({ "tips": tips, "opened": opened, "badge": badge }),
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

    j.step("a Retry that fails again still shows the failure");
    let failing = created(&mut j, "Failed start", "$WS_FAILED");
    let parked = claude.with_extension("off");
    std::fs::rename(&claude, &parked).expect("take the harness away");
    let shown = open(&mut shell, &failing);
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.type_text("E2E_FAILED_START");
    shell.key("enter");
    let activity = |d: &Value| d["shell"]["rowActivity"][failing.as_str()].clone();
    let (failed, d) = shell.wait(START, |d| {
        failed_start(d).is_some() && activity(d) == "error"
    });
    let card = failed_start(&d).unwrap_or_default();
    let retried = shell.click(&format!("auth:{card}:retry"));
    let failures = |d: &Value| {
        d["session"]["kinds"]
            .as_array()
            .map_or(0, |kinds| kinds.iter().filter(|k| *k == "exit").count())
    };
    let (failed_again, _) = shell.wait(START, |d| failures(d) == 2);
    let (_, d) = shell.wait(SETTLE, |d| activity(d) == "error");
    let after = activity(&d);
    std::fs::rename(&parked, &claude).expect("bring the harness back");
    j.guard(
        "the workstream reads as failed after the first failure and after the second",
        shown && failed && retried && failed_again && after == "error",
        json!({ "activity": after, "failures": failures(&d) }),
    );

    j.step(
        "with that failed chat still open, a second session waiting on a permission takes the row",
    );
    goal_stub::control(&sandbox, "ask", "");
    io.handle().block_on(async {
        let (session, _, _, events) = client
            .start_stage_session_stream(
                failing.clone(),
                Stage::General,
                "E2E_ASK".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.alias(&session.id, "$ASKING_SESSION");
        j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("launch_and_converse");
        drop(events);
    });
    let (asking, d) = shell.wait(SETTLE, |d| {
        activity(d) == "needs-you" && sidebar_line(d, &failing).as_deref() == Some("Permission")
    });
    goal_stub::clear(&sandbox, "ask");
    shell.click("projects-filter");
    let (menu_ready, d_filter) = shell.wait(SETTLE, |d| painted(d, "menu:filter:needs-you"));
    let has_merge_filter = painted(&d_filter, "menu:filter:merge");
    let picked = menu_ready && shell.click("menu:filter:needs-you");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    let row = format!("workstreams:{failing}");
    let (filtered, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"].is_null() && painted(d, "projects-filter-bar")
    });
    shell.next_frames(2);
    let kept = painted(&shell.dump(), &row);
    shell.click("projects-filter-clear");
    j.guard(
        "it reads needs-you, names the ask, and the needs-you filter keeps it",
        asking && picked && has_merge_filter && filtered && kept,
        json!({ "activity": activity(&d), "line": sidebar_line(&d, &failing), "kept": kept, "mergeFilter": has_merge_filter }),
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
    let mux_ready = {
        let deadline = std::time::Instant::now() + SETTLE;
        loop {
            shell.next_frames(1);
            if shell.nav(|n, _, cx| n.app_settings(cx).is_some_and(|s| s.multiplexer.enabled)) {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
            shell.advance_clock(Duration::from_millis(50));
        }
    };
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
    // WHY: a focused terminal consumes Ctrl+T on Linux, so + opens the engine menu.
    let requested = if cfg!(target_os = "macos") {
        shell.chord("tab.new").1
    } else {
        shell.click("tab-new:1")
            && shell
                .wait(SETTLE, |d| painted(d, "menu:new-agent:claude-code"))
                .0
            && shell.click("menu:new-agent:claude-code")
    };
    let (added, d) = shell.wait(SETTLE, |d| agent(d, 2));
    j.guard(
        "both tabs are claude-code terminal agents",
        mux_ready && shown && seeded && requested && added,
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
    // The click's relaunch runs on the shell's executor, so the wait pumps it rather than polling.
    let (relaunched, _) = shell.wait(START, |_| {
        let lines = launches();
        lines.len() > before
            && lines
                .last()
                .is_some_and(|l| l.contains("--dangerously-skip-permissions"))
    });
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

    j.step("an unhooked agent's dot reads its output: a prompt blocks it, output works it, quiet after work is done");
    // `detectState`: launched with agent control off, nothing reports this agent's state.
    let builtin = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings")
        .multiplexer
        .engines
        .into_iter()
        .find(|e| e.id == "claude-code")
        .map(|e| (e.command, e.args))
        .unwrap_or_default();
    // WHY: an agent's notices name it by its title once it has one, and that can land at any time.
    goal_stub::control(&sandbox, "hold-title", "");
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    io.handle().block_on(async {
        set_level(&mut j, &client, AgentControlLevel::Off).await;
        set_engine(&mut j, &client, "claude-code", &pty_claude, &[]).await;
    });
    let unhooked = created(&mut j, "Unhooked CLI", "$WS_UNHOOKED");
    let shown = open(&mut shell, &unhooked);
    let (up, d) = shell.wait(START, |d| screen_has(d, "Try \"work\""));
    let pty = shown_tab(&d)
        .and_then(|t| t["view"]["terminalId"].as_str())
        .unwrap_or_default()
        .to_string();
    let write = |text: &str| {
        io.handle()
            .block_on(client.terminal_write(pty.clone(), keystrokes(text)))
            .is_ok()
    };
    let (launched, l) = shell.wait(SETTLE, |d| shown_dot(d).0.as_deref() == Some("ok"));
    let asked = write("ask\n");
    let (blocked, b) = shell.wait(SETTLE, |d| shown_dot(d).0.as_deref() == Some("warn"));
    // A lone Esc closes the prompt once no arrow's bytes follow it.
    let closed = write("\x1b") && shell.wait(SETTLE, |d| screen_has(d, "Try \"work\"")).0;
    let streamed = write("stream\n");
    let (working, w) = shell.wait(SETTLE, |d| shown_dot(d) == (Some("working".into()), true));
    let (done, o) = shell.wait(SETTLE, |d| shown_dot(d).0.as_deref() == Some("ok"));
    j.guard(
        "quiet after its launch's output reads done",
        shown && up && launched,
        json!({ "tone": shown_dot(&l).0 }),
    );
    j.guard(
        "a permission prompt reads blocked",
        asked && blocked,
        json!({ "tone": shown_dot(&b).0 }),
    );
    j.guard(
        "streaming output reads working, pulsing",
        closed && streamed && working,
        json!({ "closed": closed, "tone": shown_dot(&w).0, "pulse": shown_dot(&w).1 }),
    );
    j.guard(
        "quiet after the work reads done",
        done,
        json!({ "tone": shown_dot(&o).0 }),
    );

    j.step("an agent going blocked notifies unless its terminal is on screen in the active window, opened or not");
    // `maybeNotifyBlocked`: the regex's blocked edge, then a hooked agent's.
    let paused = (
        "Unhooked CLI: Claude Code needs an answer".to_string(),
        "Bash command · rm -rf build · Do you want to proceed?".to_string(),
    );
    let hooked_ask = (
        "Hooked CLI: Claude Code needs permission".to_string(),
        "Bash · rm -rf build".to_string(),
    );
    let blocked_once = |shell: &mut Shell, write: &dyn Fn(&str) -> bool| {
        let asked = write("ask\n");
        let (blocked, _) = shell.wait(SETTLE, |d| shown_dot(d).0.as_deref() == Some("warn"));
        asked && blocked
    };
    // The redrawn box replaces the prompt's rows, so the dot leaves blocked with no more output.
    let close_prompt = |shell: &mut Shell, write: &dyn Fn(&str) -> bool| {
        write("\x1b")
            && shell
                .wait(SETTLE, |d| {
                    screen_has(d, "Try \"work\"") && shown_dot(d).0.as_deref() != Some("warn")
                })
                .0
    };
    shell.set_active(true);
    let from = notified(&shell.dump()).len();
    let active_block = blocked_once(&mut shell, &write);
    shell.next_frames(2);
    let while_active = notified_since(&shell.dump(), from);
    let reopened = close_prompt(&mut shell, &write);
    shell.set_active(false);
    let from = notified(&shell.dump()).len();
    let inactive_block = blocked_once(&mut shell, &write);
    let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
    let while_inactive = notified_since(&d, from);
    let closed = close_prompt(&mut shell, &write);
    shell.set_active(true);
    j.guard(
        "blocked with the window active posts nothing; inactive it posts the workstream's needs-you once",
        active_block
            && reopened
            && while_active.is_empty()
            && inactive_block
            && told
            && closed
            && while_inactive == [paused.clone()],
        json!({ "active": while_active, "inactive": while_inactive }),
    );
    // Hooked: agent control on injects the hooks, so the server reports the block.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Read));
    let hooked = created(&mut j, "Hooked CLI", "$WS_HOOKED");
    let shown = open(&mut shell, &hooked);
    let (up, d) = shell.wait(START, |d| screen_has(d, "Try \"work\""));
    let hooked_pty = shown_tab(&d)
        .and_then(|t| t["view"]["terminalId"].as_str())
        .unwrap_or_default()
        .to_string();
    let write_hooked = |text: &str| {
        io.handle()
            .block_on(client.terminal_write(hooked_pty.clone(), keystrokes(text)))
            .is_ok()
    };
    shell.set_active(false);
    let from = notified(&shell.dump()).len();
    let hooked_block = blocked_once(&mut shell, &write_hooked);
    let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
    let posted = notified_since(&d, from);
    let terminals = tabs(&d).len();
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"].is_null());
    let target = shell.click_notification(&hooked_ask.0);
    let (landed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(hooked)
            && shown_tab(d).is_some_and(|t| t["view"]["terminalId"] == json!(hooked_pty))
    });
    let same_tabs = tabs(&d).len() == terminals;
    shell.next_frames(3);
    let raised = shell.is_active();
    shell.key("escape");
    let (typed, _) = shell.wait(SETTLE, |d| {
        screen_has(d, "Try \"work\"") && shown_dot(d).0.as_deref() != Some("warn")
    });
    j.guard(
        "clicked while another app is in front, its notification brings the window forward on that terminal, which takes the keyboard",
        landed && same_tabs && raised && typed,
        json!({ "target": target["about"]["kind"], "landed": landed, "sameTabs": same_tabs, "raised": raised, "typed": typed }),
    );
    let closed = close_prompt(&mut shell, &write_hooked);
    shell.set_active(true);
    j.guard(
        "a hooked agent's report of a block posts its workstream's needs-you once",
        shown && up && hooked_block && told && closed && posted == [hooked_ask.clone()],
        json!({ "posted": posted, "blocked": hooked_block, "told": told, "closed": closed }),
    );
    // `reconcilePtyAgents`: a block reported while the link was down still posts on reconnect.
    // Esc fires no hook, so a turn settles the last block first.
    let worked = write_hooked("work\n")
        && shell
            .wait(SETTLE, |d| shown_dot(d).0.is_some_and(|dot| dot != "warn"))
            .0;
    // Typing closes the open ask first, so the agent reads working until its turn's Stop.
    let idle = |terminal: &str| {
        io.handle().block_on(async {
            let deadline = Instant::now() + SETTLE;
            loop {
                let state = (client
                    .list_pty_agents(None)
                    .await
                    .ok()
                    .into_iter()
                    .flatten())
                .find(|a| a.terminal_id == terminal)
                .map(|a| a.state);
                if state == Some(PtyAgentState::Idle) || Instant::now() > deadline {
                    return state.map(|s| format!("{s:?}"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    let prior = idle(&hooked_pty);
    shell.set_active(false);
    let from = notified(&shell.dump()).len();
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let asked = write_hooked("ask\n");
    let reported = io.handle().block_on(async {
        let deadline = Instant::now() + SETTLE;
        loop {
            let blocked = (client
                .list_pty_agents(None)
                .await
                .ok()
                .into_iter()
                .flatten())
            .any(|a| {
                a.terminal_id == hooked_pty
                    && matches!(
                        a.state,
                        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
                    )
            });
            if blocked || Instant::now() > deadline {
                return blocked;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    shell.link().cut(false);
    let (told, d) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected" && notified(d).len() > from
    });
    shell.next_frames(2);
    let posted = notified_since(&shell.dump(), from);
    let closed = close_prompt(&mut shell, &write_hooked);
    shell.set_active(true);
    j.guard(
        "a hooked agent that blocks while the link is down posts its needs-you once it reconnects",
        worked
            && lost
            && asked
            && reported
            && told
            && closed
            && posted == [hooked_ask.clone()],
        json!({ "worked": worked, "prior": prior, "lost": lost, "asked": asked, "reported": reported, "told": told, "posted": posted, "closed": closed, "state": d["connection"]["state"] }),
    );
    let settled = write_hooked("work\n")
        && shell
            .wait(SETTLE, |d| shown_dot(d).0.is_some_and(|dot| dot != "warn"))
            .0
        && idle(&hooked_pty).as_deref() == Some("Idle");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"].is_null());
    let from = notified(&shell.dump()).len();
    let asked = write_hooked("ask\n");
    shell.wait(SETTLE, |d| notified(d).len() > from);
    // WHY: a second notice for the same ask would trail the first.
    shell.wait(Duration::from_secs(2), |_| false);
    let out_of_view = notified_since(&shell.dump(), from);
    write_hooked("\x1b");

    let unopened = created(&mut j, "Never opened CLI", "$WS_UNOPENED");
    let (launched, stream, _events) = io
        .handle()
        .block_on(client.pty_launch_stream(
            unopened.clone(),
            "claude-code".into(),
            PtyLaunchSession::default(),
            80,
            24,
        ))
        .expect("pty_launch");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    let terminal = launched.terminal_id;
    j.alias(&terminal, "$PTY_UNOPENED");
    let write_unopened = |text: &str| {
        io.handle()
            .block_on(client.terminal_write(terminal.clone(), keystrokes(text)))
            .is_ok()
    };
    let ready = write_unopened("work\n") && idle(&terminal).as_deref() == Some("Idle");
    let from = notified(&shell.dump()).len();
    let asked_unopened = write_unopened("ask\n");
    shell.wait(SETTLE, |d| notified(d).len() > from);
    shell.wait(Duration::from_secs(2), |_| false);
    let never_opened = notified_since(&shell.dump(), from);
    let from = notified(&shell.dump()).len();
    shell.set_active(false);
    // WHY: a real click opens the tab before its window is in front; the harness raises it at once.
    let of = unopened.clone();
    shell.nav(move |n, _, cx| n.open_workstream(&of, cx));
    let (read, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(unopened)
            && shown_dot(d).0.as_deref() == Some("warn")
    });
    shell.wait(Duration::from_secs(3), |_| false);
    let once_opened = notified_since(&shell.dump(), from);
    write_unopened("\x1b");
    goal_stub::clear(&sandbox, "hold-title");
    let named = io.handle().block_on(async {
        let deadline = Instant::now() + SETTLE;
        loop {
            let agents = client.list_pty_agents(None).await.unwrap_or_default();
            let titled = (agents.iter()).any(|a| a.terminal_id == terminal && a.title.is_some());
            if titled || Instant::now() > deadline {
                return titled;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let next = write_unopened("work\n")
        && idle(&terminal).as_deref() == Some("Idle")
        // WHY: the app reads its lists only while the shell waits.
        && !shell.wait(Duration::from_secs(1), |_| false).0
        && write_unopened("ask\n");
    shell.wait(SETTLE, |d| notified(d).len() > from);
    shell.wait(Duration::from_secs(2), |_| false);
    let next_asked = notified_since(&shell.dump(), from);
    let titled = "Never opened CLI: Goal E2E needs permission";
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(false);
    shell.click_notification(titled);
    let (opens, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(unopened)
    });
    let opens = opens && shell.is_active();
    write_unopened("\x1b");
    idle(&terminal);
    shell.wait(Duration::from_secs(1), |_| false);
    let ignored = shell.click_dismisses(titled);
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.click_notification(titled);
    let (unsure, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(unopened)
    });
    let unsure = lost && unsure && shell.is_active();
    shell.link().cut(false);
    shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected"
    });
    j.guard(
        "a click on that ask's notification opens the terminal while it is open, only dismisses it once it is closed, and opens it when the link is down",
        opens && ignored && unsure,
        json!({ "opens": opens, "ignored": ignored, "linkDown": unsure }),
    );
    j.guard(
        "opened while the window is behind, that terminal posts nothing more for the ask, and its next ask posts once, under the title it has by then",
        read && once_opened.is_empty() && named && next && next_asked == [("Never opened CLI: Goal E2E needs permission".to_string(), hooked_ask.1.clone())],
        json!({ "read": read, "opened": once_opened, "named": named, "next": next_asked }),
    );
    shell.set_active(true);
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    j.guard(
        "with the window active, a terminal out of view posts its ask once, and so does one never opened",
        settled
            && asked
            && out_of_view == [hooked_ask.clone()]
            && ready
            && asked_unopened
            && never_opened == [("Never opened CLI: Claude Code needs permission".to_string(), hooked_ask.1.clone())],
        json!({ "settled": settled, "ready": ready, "outOfView": out_of_view, "neverOpened": never_opened }),
    );
    io.handle().block_on(update_settings(&mut j, &client, |s| {
        s.multiplexer.notify_on_blocked = false;
    }));
    let switched_off = |shell: &mut Shell| {
        write_unopened("work\n");
        idle(&terminal);
        let from = notified(&shell.dump()).len();
        write_unopened("ask\n");
        shell.wait(Duration::from_secs(4), |_| false);
        let posted = notified_since(&shell.dump(), from);
        write_unopened("\x1b");
        posted
    };
    let ask_off = switched_off(&mut shell);
    // WHY: without the mark of an ask it is any other notice about a terminal, as "was not resumed" is.
    shell.link().hide_key("asking");
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    let other_off = switched_off(&mut shell);
    io.handle().block_on(update_settings(&mut j, &client, |s| {
        s.multiplexer.notify_on_blocked = true;
    }));
    j.guard(
        "with the setting off a terminal's ask posts nothing, and its other notices still post",
        ask_off.is_empty() && other_off.len() == 1,
        json!({ "ask": ask_off, "other": other_off }),
    );
    io.handle().block_on(async {
        update_settings(&mut j, &client, |s| {
            if let Some(e) = s
                .multiplexer
                .engines
                .iter_mut()
                .find(|e| e.id == "claude-code")
            {
                (e.command, e.args) = builtin;
            }
        })
        .await;
        set_level(&mut j, &client, AgentControlLevel::Read).await;
    });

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

    j.step("under the multiplexer, + offers the enabled engines in settings' order with the default marked, then Native chat and Configure engines…");
    let engines_ws = created(&mut j, "Engines", "$WS_ENGINES");
    let shown = open(&mut shell, &engines_ws);
    shell.wait(SETTLE, |d| tabs(d).len() == 1);
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    let before = settings.multiplexer.clone();
    settings.multiplexer.default_engine_id = "codex".into();
    settings.multiplexer.engines = hyprlayer_core::settings::Engine::builtins()
        .into_iter()
        .map(|e| hyprlayer_core::settings::Engine {
            enabled: e.id != "gemini",
            ..e
        })
        .collect();
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
    shell.nav(|n, _, cx| n.services.settings.update(cx, |s, cx| s.refresh(cx)));
    // The open menu keeps the engines it opened with, so it opens once the client has the change.
    let default_id = |shell: &mut Shell| {
        shell.nav(|n, _, cx| {
            n.services
                .settings
                .read(cx)
                .view()
                .map(|s| s.multiplexer.default_engine_id)
        })
    };
    let deadline = Instant::now() + SETTLE;
    while default_id(&mut shell).as_deref() != Some("codex") && Instant::now() < deadline {
        shell.wait(Duration::from_millis(100), |_| false);
    }
    let opened = shell.click("tab-new:1")
        && shell
            .wait(SETTLE, |d| painted(d, "menu:new-agent:codex:default"))
            .0;
    let d = shell.dump();
    let mut rows: Vec<(f32, String)> = under(&d, "menu:new-agent:")
        .into_iter()
        .filter(|id| !id.ends_with(":default"))
        .filter_map(|id| {
            let y = f32::from(shell.bounds_of(&id)?.origin.y);
            Some((y, id.trim_start_matches("menu:new-agent:").to_string()))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let order: Vec<String> = rows.into_iter().map(|(_, id)| id).collect();
    let marked = under(&d, "menu:new-agent:")
        .into_iter()
        .filter(|id| id.ends_with(":default"))
        .collect::<Vec<_>>();
    let picked = shell.click("menu:new-agent:codex");
    let (spawned, d) = shell.wait(SETTLE, |d| {
        tabs(d).iter().any(|(kind, key)| {
            kind == "terminal" && key.as_deref().is_some_and(|k| k.starts_with("agent:codex"))
        })
    });
    j.guard(
        "the menu lists Claude Code, Codex, Antigravity and OpenCode but not the disabled Gemini, marks Codex, and Codex opens a codex agent tab",
        shown
            && opened
            && order
                == [
                    "title",
                    "claude-code",
                    "codex",
                    "antigravity",
                    "opencode",
                    "chat",
                    "configure",
                ]
            && marked == ["menu:new-agent:codex:default"]
            && picked
            && spawned,
        json!({
            "order": order,
            "marked": marked,
            "tabs": tabs(&d).iter().map(|(k, key)| {
                // A launched agent's key carries its terminal id after `@`.
                let key = key.as_deref().unwrap_or("").split('@').next().unwrap_or("");
                format!("{k}:{key}")
            }).collect::<Vec<_>>(),
        }),
    );
    let chat = shell.click("tab-new:1")
        && shell.wait(SETTLE, |d| painted(d, "menu:new-agent:chat")).0
        && shell.click("menu:new-agent:chat");
    let (chatted, d) = shell.wait(SETTLE, |d| {
        tabs(d).iter().filter(|(kind, _)| kind == "session").count() == 1
    });
    j.guard(
        "Native chat opens a session tab",
        chat && chatted,
        json!({ "kinds": tabs(&d).iter().map(|(k, _)| k.clone()).collect::<Vec<_>>() }),
    );
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    settings.multiplexer = before;
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");

    j.step("a tab's mode suggests the newest doc of the kind the workstream's sessions wrote");
    // Back off the CLI default the step above set, so these tabs hold composers again.
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    settings.multiplexer.enabled = false;
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
    let docs_ws = created(&mut j, "Doc chips", "$WS_DOCS");
    let research_doc = sandbox
        .root
        .join("thoughts/shared/research/2026-01-01-auth.md")
        .display()
        .to_string();
    let chip = format!("doc-chip:{research_doc}");
    let tag = format!("doc-suggested:{research_doc}");
    std::fs::create_dir_all(Path::new(&research_doc).parent().expect("a research dir"))
        .expect("create the research dir");
    std::fs::write(&research_doc, "# auth\n").expect("write the research doc");
    goal_stub::control(&sandbox, "script", &wrote(&research_doc));
    let writer = start(&io, &mut j, &client, &docs_ws, "E2E_WROTE_RESEARCH");
    j.alias(&writer, "$WRITER_SESSION");
    // The writing session's own tab, so its transcript is read and the write is seen; the seed
    // adopts a running session, so one is opened only when it did not.
    let shown = open(&mut shell, &docs_ws);
    if !select_tab(&mut shell, |t| t["key"] == writer.as_str()) {
        let (ws_docs, keyed) = (docs_ws.clone(), writer.clone());
        shell.nav(move |n, _, cx| {
            n.open_tab(&ws_docs, TabSpec::keyed("session", keyed, "Writer"), cx)
        });
    }
    let (wrote_doc, _) = shell.wait(START, |d| {
        d["session"]["id"] == writer.as_str()
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "tool"))
    });
    goal_stub::clear(&sandbox, "script");
    let fresh_tab = shell.chord("tab.new").1;
    let (general, d) = shell.wait(SETTLE, |d| start_text(d).is_some());
    j.guard(
        "a general tab suggests nothing, whatever the workstream wrote",
        shown && wrote_doc && fresh_tab && general && !painted(&d, &chip),
        json!({ "wrote": wrote_doc, "chip": painted(&d, &chip), "docs": start_docs(&d) }),
    );
    let planning = pick_mode(&mut shell, "plan");
    let (suggested, d) = shell.wait(SETTLE, |d| painted(d, &chip));
    let dismissed_tab = active_tab(&d);
    j.guard(
        "plan mode suggests the research doc, marked Suggested",
        planning && suggested && painted(&d, &tag),
        json!({ "tag": painted(&d, &tag), "docs": start_docs(&d) }),
    );

    j.step("a dismissed suggestion stays dismissed on that tab alone, across a relaunch");
    let dismissed = shell.click(&format!("doc-detach:{research_doc}"));
    let (gone, _) = shell.wait(SETTLE, |d| !painted(d, &chip));
    // The tab state reaches disk on the io thread.
    std::thread::sleep(Duration::from_secs(1));
    let mut shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let reopened = open(&mut shell, &docs_ws);
    // A view is built for the shown tab only, so the writer's tab is selected once to read it.
    // Its write has to be read back before "no chip" can mean the dismissal and not an empty memo.
    let writer_tab = select_tab(&mut shell, |t| t["key"] == writer.as_str())
        && shell
            .wait(START, |d| {
                d["session"]["id"] == writer.as_str()
                    && d["session"]["kinds"]
                        .as_array()
                        .is_some_and(|k| k.iter().any(|k| k == "tool"))
            })
            .0;
    // A tab's mode is its composer's and no part of the saved spec, so plan is picked again.
    let back =
        select_tab(&mut shell, |t| t["id"] == dismissed_tab) && pick_mode(&mut shell, "plan");
    // `back` carries the mode pick; a badge read would take the first tab's, not this one's.
    let (still_gone, d) = shell.wait(SETTLE, |d| start_text(d).is_some() && !painted(d, &chip));
    let another = shell.chord("tab.new").1 && pick_mode(&mut shell, "plan");
    let (offered, d2) = shell.wait(SETTLE, |d| painted(d, &chip));
    j.guard(
        "the tab that dismissed it never shows it again, while a new plan tab is offered it",
        dismissed && gone && reopened && writer_tab && back && still_gone && another && offered,
        json!({
            "dismissed": painted(&d, &chip),
            "offered": painted(&d2, &chip),
            "docs": start_docs(&d2),
        }),
    );

    j.step("the tab's docs go out ahead of the user's own attachments, and its chips then stop");
    let picked = sandbox.root.join("thoughts/notes.txt");
    std::fs::create_dir_all(picked.parent().expect("a parent")).expect("create the notes dir");
    std::fs::write(&picked, "notes\n").expect("write the notes");
    let attached = shell.click("composer:attach")
        && shell
            .wait(SETTLE, |d| painted(d, "composer:attach:files"))
            .0
        && shell.click("composer:attach:files");
    shell.pick_paths(vec![picked.clone()]);
    let (staged, d) = shell.wait(SETTLE, |d| start_attachments(d) == 1);
    let order_before = start_docs(&d);
    // One `space-y-1.5 px-3 pt-2.5` wrapper holds both rows, so they share a left edge and the
    // cards sit 6 under the chips, not a second block's own 10 of top padding.
    let chip_row = shell.bounds_of("composer:doc-chips");
    let card_row = shell.bounds_of("composer:attachments");
    let spacing = chip_row.zip(card_row).map(|(chips, cards)| {
        (
            f32::from(cards.origin.y - (chips.origin.y + chips.size.height)),
            f32::from(cards.origin.x - chips.origin.x),
        )
    });
    j.guard(
        "the chips and the attachment cards share one wrapper, 6 apart",
        spacing == Some((6., 0.)),
        json!({ "gap": spacing.map(|s| s.0), "indent": spacing.map(|s| s.1) }),
    );
    shell.type_text("E2E_WITH_DOCS");
    shell.key("enter");
    let (started, d) = shell.wait(START, |d| {
        tabs(d).iter().any(|(kind, key)| {
            kind == "session" && key.is_some() && key.as_deref() != Some(&writer)
        })
    });
    let sent = tabs(&d)
        .into_iter()
        .find_map(|(kind, key)| key.filter(|k| kind == "session" && k != &writer))
        .unwrap_or_default();
    j.alias(&sent, "$SENT_SESSION");
    let listed = poll(START, || {
        Some(relevant_docs(&io, &client, &sent)).filter(|docs| !docs.is_empty())
    })
    .unwrap_or_default();
    let (hidden, d) = shell.wait(SETTLE, |d| !painted(d, &chip));
    j.guard(
        "the suggested doc goes first, the picked file after it, and the chips leave the composer",
        attached
            && staged
            && started
            && hidden
            && listed == [research_doc.clone(), picked.display().to_string()]
            && order_before == ["research?"],
        json!({ "sent": listed.len(), "docsBeforeStart": order_before, "chip": painted(&d, &chip) }),
    );

    j.step("a plan session follows the plan it writes, not the one it was handed");
    let plans = sandbox.root.join("thoughts/shared/plans");
    std::fs::create_dir_all(&plans).expect("create the plans dir");
    let handed = plans.join("handed.md").display().to_string();
    let written = plans.join("written.md").display().to_string();
    std::fs::write(&handed, "# Handed plan\n").expect("write the handed plan");
    std::fs::write(&written, "# Written plan\n").expect("write the written plan");
    j.alias(&handed, "$HANDED_PLAN");
    j.alias(&written, "$WRITTEN_PLAN");
    let planning = created(&mut j, "Plan chat", "$WS_PLANNING");
    goal_stub::control(&sandbox, "script", &wrote(&written));
    let planner = start_with(
        &io,
        &mut j,
        &client,
        &planning,
        Stage::Plan,
        "E2E_PLAN",
        vec![handed.clone()],
    );
    j.alias(&planner, "$PLANNER_SESSION");
    let shown = open(&mut shell, &planning);
    if !select_tab(&mut shell, |t| t["key"] == planner.as_str()) {
        let (ws, keyed) = (planning.clone(), planner.clone());
        shell.nav(move |n, _, cx| n.open_tab(&ws, TabSpec::keyed("session", keyed, "Planner"), cx));
    }
    // The switcher offers Plan once the session names one; picking it is the user's own choice,
    // which auto-open never overrides.
    let (switcher, _) = shell.wait(START, |d| painted(d, "aside-view:plan"));
    shell.click("aside-view:plan");
    // Waits for the approval too: its reason moves with the turn, so only its presence is evidence.
    let (followed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["aside"]["plan"]["approve"]["shown"] == json!(true)
    });
    j.guard(
        "its aside holds the plan it wrote, not the plan its prompt handed it",
        shown && switcher && followed && d["shell"]["aside"]["plan"]["file"] == json!("written.md"),
        json!({
            "plan": d["shell"]["aside"]["plan"]["file"],
            "view": d["shell"]["aside"]["view"],
            "approve": d["shell"]["aside"]["plan"]["approve"]["shown"],
        }),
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
    // The doc steps turned the CLI default off; a new workstream's tab is claude's terminal again.
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    settings.multiplexer.enabled = true;
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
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
        // Each pair's order, not its pixels, so the golden holds across fonts and platforms.
        json!({ "ordered": bar.windows(2).map(|w| left_of(w[0], w[1])).collect::<Vec<_>>() }),
    );

    j.step("a claude terminal shows only the percent claude reported");
    report_context(&io, &client, &sandbox, &terminal, 90);
    let (alone, seen) = percent_alone(&mut shell, 90);
    j.guard(
        "claude's meter reads its own 90%, with that alone in its tooltip, and a click opens nothing",
        alone,
        seen,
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

    j.step("a codex terminal shows the exact share of its token pair");
    let codex_tui = install(&sandbox, "pty-codex", PTY_CODEX);
    let codex = open_engine(&mut j, &mut shell, &io, &client, "codex", &codex_tui);
    j.alias(&codex, "$CODEX_TERMINAL");
    let hooked = launch_log(&sandbox, &codex).join("hooks.log");
    poll(START, || hooked.exists().then_some(())).expect("the codex's SessionStart hook");
    io.handle().block_on(type_line(&client, &codex, "rollout"));
    shell.wait(SETTLE, |d| painted(d, "status:ctx"));
    let tips = shell.hover_tips("status:ctx");
    let opened =
        shell.click("status:ctx") && shell.wait(SETTLE, |d| painted(d, "status:ctx:popover")).0;
    let shown = shell.dump()["shell"]["controls"]["context"].clone();
    shell.key("escape");
    j.guard(
        "16042 of 258400, which codex calls 2%, reads 6% on the meter, and 6.2% used, 93.8% free and a 6.2% bar in the pop-up",
        opened
            && tips == ["Context 16.0k / 258.4k"]
            && shown
                == json!({
                    "percent": 6,
                    "detail": {
                        "tokens": "16.0k / 258.4k",
                        "share": 6.2,
                        "used": "6.2%",
                        "free": "93.8%",
                    },
                }),
        json!({ "opened": opened, "tips": tips, "context": shown }),
    );

    j.step("an Antigravity agent shows only the percent it reported");
    let agy = open_engine(&mut j, &mut shell, &io, &client, "antigravity", &tui);
    j.alias(&agy, "$AGY_TERMINAL");
    report_context(&io, &client, &sandbox, &agy, 90);
    let (alone, seen) = percent_alone(&mut shell, 90);
    j.guard(
        "its meter's tooltip is the percent alone, and a click opens nothing",
        alone,
        seen,
    );

    shell.quit();
    j.finish();
}
