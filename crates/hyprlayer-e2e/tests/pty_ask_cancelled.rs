//! A spawner's `stop_agent` cancels its PTY agent's question or permission prompt. claude fires no
//! hook for that, so only the screen shows the agent idle again, and it takes messages once more.
//! A prompt still on screen keeps refusing them, and an answered question stops blocking at once.
//!
//! The caller is `goal_stub`'s claude stand-in driven through `hyprlayer-server mcp`; its PTY
//! child is `agent_stub`'s PTY claude.

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, agent_env, env_var, install, launch_log, lines, set_engine, set_level,
    tool_failed, tool_text, type_line,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
/// Past the settle's 2 s of quiet, so a settle that would idle the agent has.
const PAST_SETTLE: Duration = Duration::from_secs(4);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_ask_cancelled() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("pty_ask_cancelled", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Asks").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    let lead = start_lead(&mut j, &c, &sandbox, &ws).await;
    let lead_env = agent_env(&sandbox, &lead);
    j.alias(env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&lead_env, false);
    mcp.initialize("2025-06-18").await;

    j.step("the lead spawns a hooked PTY claude");
    let spawned = mcp
        .call("spawn_agent", json!({ "terminal_engine": "claude-code" }))
        .await;
    let term = text(&parsed(&spawned), "/terminalId");
    j.alias(&term, "$PTY");
    let log = launch_log(&sandbox, &term);
    let stdin = log.join("stdin.log");
    let hooks = log.join("hooks.log");
    let hook_count = |name: &str| lines(&hooks).iter().filter(|line| *line == name).count();
    let all_released =
        || hook_count("PermissionRequest exit=0") == hook_count("PermissionRequest held");
    let idle = reaches(&c, &ws, &term, "idle").await;
    j.guard(
        "it starts idle",
        idle,
        json!({ "state": pty_state(&c, &ws, &term).await }),
    );

    for (line, asking) in [
        ("question", "awaiting_question"),
        ("ask", "awaiting_permission"),
    ] {
        j.step(&format!("{line}: cancelled by stop_agent"));
        type_line(&c, &term, line).await;
        let opened = reaches(&c, &ws, &term, asking).await;
        let before = lines(&stdin).len();
        let refused = refusal(
            &mcp.call(
                "message_agent",
                json!({ "terminal_id": term, "text": "E2E_WHILE_ASKING" }),
            )
            .await,
        );
        j.guard(
            &format!("while it reads {asking}, a message is refused and nothing reaches the TUI"),
            opened && refused.contains("asking its user something") && lines(&stdin).len() == before,
            json!({ "opened": opened, "refusal": refused, "typedSince": lines(&stdin).len() - before }),
        );

        let stopped = mcp.call("stop_agent", json!({ "terminal_id": term })).await;
        let idled = reaches(&c, &ws, &term, "idle").await;
        let released = eventually(IO, all_released).await;
        let last_hook = lines(&hooks)
            .into_iter()
            .rfind(|l| !l.starts_with("PermissionRequest exit="));
        j.guard(
            "with no hook after the Esc, the agent's input box on screen settles it idle, which lets go of a held ask's hook",
            !tool_failed(&stopped) && idled && released,
            json!({ "stopped": tool_text(&stopped), "state": pty_state(&c, &ws, &term).await, "lastHook": last_hook, "released": released }),
        );

        let text = format!("E2E_AFTER_{}", line.to_uppercase());
        let sent = mcp
            .call(
                "message_agent",
                json!({ "terminal_id": term, "text": text }),
            )
            .await;
        let closing = format!("{text}\x1b[201~");
        let typed = eventually(IO, || lines(&stdin).last() == Some(&closing)).await;
        j.guard(
            "a message after the cancel is typed into the TUI",
            !tool_failed(&sent) && typed,
            json!({ "sent": tool_text(&sent), "typed": typed }),
        );
    }

    j.step("ask: cancelled while the agent is slow to repaint");
    type_line(&c, &term, "ask").await;
    let opened = reaches(&c, &ws, &term, "awaiting_permission").await;
    let stall = log.join("stall");
    std::fs::write(&stall, "").expect("stall the TUI");
    let stopped = mcp.call("stop_agent", json!({ "terminal_id": term })).await;
    tokio::time::sleep(PAST_SETTLE).await;
    let unpainted = pty_state(&c, &ws, &term).await;
    std::fs::remove_file(&stall).expect("let the TUI go on");
    let idled = reaches(&c, &ws, &term, "idle").await;
    let released = eventually(IO, all_released).await;
    j.guard(
        "it reads asking while the prompt is still painted, and idle once the input box is, with the ask's hook let go",
        opened
            && !tool_failed(&stopped)
            && unpainted.as_deref() == Some("awaiting_permission")
            && idled
            && released,
        json!({ "opened": opened, "stopped": tool_text(&stopped), "unpainted": unpainted, "state": pty_state(&c, &ws, &term).await, "released": released }),
    );

    j.step("a message waits out a repaint");
    let paints = log.join("paint.log");
    type_line(&c, &term, "repaint").await;
    let cleared = eventually(IO, || paints.exists()).await;
    let sent = mcp
        .call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_AFTER_REPAINT" }),
        )
        .await;
    let typed = eventually(IO, || {
        lines(&stdin).last().map(String::as_str) == Some("E2E_AFTER_REPAINT\x1b[201~")
    })
    .await;
    j.guard(
        "a screen cleared but not yet repainted shows no prompt, so the message waits for the input box and is typed",
        cleared && !tool_failed(&sent) && typed,
        json!({ "cleared": cleared, "sent": tool_text(&sent), "typed": typed }),
    );

    j.step("an answered question reads working, not asking");
    type_line(&c, &term, "question-ask").await;
    let opened = reaches(&c, &ws, &term, "awaiting_permission").await;
    type_line(&c, &term, "answer").await;
    let working = reaches(&c, &ws, &term, "working").await;
    let sent = mcp
        .call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_AFTER_ANSWER" }),
        )
        .await;
    j.guard(
        "after its PermissionRequest and its answer's PostToolUse, more tool hooks read working and a message goes",
        opened && working && !tool_failed(&sent),
        json!({ "opened": opened, "state": pty_state(&c, &ws, &term).await, "sent": tool_text(&sent) }),
    );

    j.step("two asks with one key need two answers");
    let asks = hook_count("PermissionRequest held");
    type_line(&c, &term, "ask").await;
    type_line(&c, &term, "ask").await;
    let opened = eventually(IO, || hook_count("PermissionRequest held") == asks + 2).await
        && reaches(&c, &ws, &term, "awaiting_permission").await;
    let answers = hook_count("PostToolUse exit=0");
    type_line(&c, &term, "ran").await;
    let answered = eventually(IO, || hook_count("PostToolUse exit=0") == answers + 1).await;
    let after_one = reaches(&c, &ws, &term, "awaiting_permission").await;
    type_line(&c, &term, "ran").await;
    let after_both = reaches(&c, &ws, &term, "working").await;
    let released = eventually(IO, all_released).await;
    j.guard(
        "the first answer leaves it asking, the second reads working, and both asks' held hooks end",
        opened && answered && after_one && after_both && released,
        json!({ "afterOne": after_one, "afterBoth": pty_state(&c, &ws, &term).await, "released": released }),
    );

    j.step("a question still on screen keeps refusing messages");
    type_line(&c, &term, "question").await;
    let opened = reaches(&c, &ws, &term, "awaiting_question").await;
    // A key that leaves the prompt up arms the settle, which must not idle it.
    c.terminal_write(term.clone(), hyprlayer_e2e::keystrokes("x"))
        .await
        .expect("terminal_write");
    tokio::time::sleep(PAST_SETTLE).await;
    let state = pty_state(&c, &ws, &term).await;
    let refused = refusal(
        &mcp.call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_STILL_ASKING" }),
        )
        .await,
    );
    j.guard(
        "past the settle it still reads awaiting_question, and a message is refused",
        opened
            && state.as_deref() == Some("awaiting_question")
            && refused.contains("asking its user something"),
        json!({ "state": state, "refusal": refused }),
    );

    j.step("a message right after a model change waits for its picker to close");
    set_engine(&mut j, &c, "claude-code", &pty_claude, &["--stub-tui"]).await;
    let spawned = mcp
        .call("spawn_agent", json!({ "terminal_engine": "claude-code" }))
        .await;
    let tui = text(&parsed(&spawned), "/terminalId");
    j.alias(&tui, "$TUI");
    let idle = reaches(&c, &ws, &tui, "idle").await;
    let log = launch_log(&sandbox, &tui);
    let keep_open = log.join("keep-open");
    std::fs::write(&keep_open, "").expect("keep the picker open");
    let ((changed, sent), _) = tokio::join!(
        async {
            let changed = c
                .pty_agent_set_model(tui.clone(), "claude-opus-5-5".into())
                .await;
            let sent = mcp
                .call(
                    "message_agent",
                    json!({ "terminal_id": tui, "text": "E2E_AFTER_CHANGE" }),
                )
                .await;
            (changed, sent)
        },
        async {
            shows_model(&c, &ws, &tui, "claude-opus-5-5").await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            std::fs::remove_file(&keep_open).expect("let the picker close");
        }
    );
    let typed = eventually(IO, || {
        let input = typed_bytes(&lines(&log.join("keys.log")));
        input.ends_with('\r') && input.contains("E2E_AFTER_CHANGE")
    })
    .await;
    let changed = changed.map(|outcome| json!(outcome)).ok();
    j.guard(
        "with /model's picker still up after claude reports the switch, a message sent once the change ends is typed and submitted",
        idle && changed == Some(json!("applied")) && !tool_failed(&sent) && typed,
        json!({ "changed": changed, "sent": refusal(&sent), "typed": typed }),
    );

    j.finish();
}

async fn start_lead(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(PermissionMode::Default),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$LEAD");
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let done = async || {
        c.get_session_log(session.id.clone())
            .await
            .expect("get_session_log")
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
    };
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline && !done().await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eventually(IO, || {
        !env_var(&agent_env(sandbox, &session.id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    session.id
}

async fn shows_model(c: &RpcClient, ws: &str, terminal: &str, model: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let shown = c
            .list_pty_agents(Some(ws.to_string()))
            .await
            .expect("list_pty_agents")
            .into_iter()
            .any(|a| a.terminal_id == terminal && a.status.model.as_deref() == Some(model));
        if shown {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn typed_bytes(keys: &[String]) -> String {
    let bytes: Vec<u8> = keys
        .iter()
        .filter_map(|key| u8::from_str_radix(key.strip_prefix("input ")?, 16).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// A refused tool's first line, `<code>: <message>`; `ok` when it was not refused.
fn refusal(result: &Value) -> String {
    if !tool_failed(result) {
        return "ok".into();
    }
    tool_text(result)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

async fn pty_state(c: &RpcClient, ws: &str, terminal: &str) -> Option<String> {
    c.list_pty_agents(Some(ws.to_string()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find(|a| a.terminal_id == terminal)
        .map(|a| a.state.as_str().to_string())
}

async fn reaches(c: &RpcClient, ws: &str, terminal: &str, want: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if pty_state(c, ws, terminal).await.as_deref() == Some(want) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
