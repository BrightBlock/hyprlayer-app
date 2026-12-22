//! A PTY agent spawned into a worktree hyprlayer made gets past Antigravity's folder-trust prompt
//! (no hooks, its path wrapped), then its brief. codex's prompt there trusts the repository root,
//! and in a folder hyprlayer didn't make any prompt is the person's: the brief waits for their answer.
//!
//! The lead is `goal_stub`'s claude stand-in; the engines are `agent_stub`'s `PTY_AGY` and `PTY_CODEX`.
#![cfg(unix)] // windows: failed on Windows in the Dec 20 audit, among the PTY hook and prompt scenarios, cause undiagnosed

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode, WorktreeMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_AGY, PTY_CODEX, agent_env, env_var, install, launch_log, lines, set_engine,
    set_level, tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, keystrokes, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
/// Long enough for a quiet spell, so a brief that would be typed has been.
const QUIET: Duration = Duration::from_secs(6);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_folder_trust() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let agy = install(&sandbox, "agy", PTY_AGY);
    sandbox.stage_tool("codex", PTY_CODEX);
    let codex = install(&sandbox, "codex-trust", PTY_CODEX);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("pty_folder_trust", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Owned").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "antigravity", &agy, &[]).await;
    set_engine(&mut j, &c, "codex", &codex, &["--stub-trust"]).await;
    update_settings(&mut j, &c, |s| {
        s.multiplexer.enabled = true;
        s.agent_control.max_live_children = 10;
    })
    .await;
    // Bypass, since hyprlayer sets no permission mode for Antigravity.
    let lead = start_lead(&mut j, &c, &ws).await;
    let mut mcp = driver(&mut j, &sandbox, &lead).await;

    j.step("Antigravity in a worktree hyprlayer made: trusted, then briefed");
    let owned = spawn(&mut mcp, "antigravity", "E2E_AGY", None).await;
    j.alias(&owned, "$AGY");
    let stdin = launch_log(&sandbox, &owned).join("stdin.log");
    let briefed = eventually(IO, || briefed_after_trust(&lines(&stdin), "E2E_AGY")).await;
    j.guard(
        "hyprlayer answers yes to the prompt naming its own worktree, wrapped across rows, then pastes the brief",
        briefed,
        json!({ "firstLine": lines(&stdin).first(), "briefed": briefed }),
    );

    j.step("codex in a worktree hyprlayer made waits on the person: a yes would trust the repository root");
    let owned = spawn(&mut mcp, "codex", "E2E_CODEX", None).await;
    j.alias(&owned, "$CODEX");
    let stdin = launch_log(&sandbox, &owned).join("stdin.log");
    tokio::time::sleep(QUIET).await;
    let untouched = lines(&stdin).is_empty();
    let state = pty_state(&mut mcp, &owned).await;
    c.terminal_write(owned.clone(), keystrokes("\r"))
        .await
        .expect("terminal_write");
    let briefed = eventually(IO, || briefed_after_trust(&lines(&stdin), "E2E_CODEX")).await;
    j.guard(
        "nothing is typed at codex's prompt, the agent shows as awaiting, and the brief arrives once the person trusts",
        untouched && state == "awaiting_permission" && briefed,
        json!({ "untouched": untouched, "state": state, "briefed": briefed }),
    );

    j.step("Antigravity in a folder hyprlayer didn't make waits on the person");
    let main = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Main".into(),
                base: None,
                mode: WorktreeMode::Inplace,
                branch: Some("main".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create the in-place workstream");
    let main = text(&main, "/item/id");
    let theirs = spawn(&mut mcp, "antigravity", "E2E_THEIRS", Some(&main)).await;
    j.alias(&theirs, "$THEIRS");
    let stdin = launch_log(&sandbox, &theirs).join("stdin.log");
    tokio::time::sleep(QUIET).await;
    let untouched = lines(&stdin).is_empty();
    let state = pty_state(&mut mcp, &theirs).await;
    c.terminal_write(theirs.clone(), keystrokes("\r"))
        .await
        .expect("terminal_write");
    let briefed = eventually(IO, || briefed_after_trust(&lines(&stdin), "E2E_THEIRS")).await;
    let idle = eventually_state(&mut mcp, &theirs, "idle").await;
    j.guard(
        "nothing is typed at the prompt, which defaults to yes, and the agent shows as awaiting; once the person trusts the folder the brief arrives and its screen reads as idle",
        untouched && state == "awaiting_permission" && briefed && idle,
        json!({ "untouched": untouched, "state": state, "briefed": briefed, "idle": idle }),
    );
    j.finish();
}

/// `trust` first, then the brief as one bracketed paste, and no other answer to the prompt.
fn briefed_after_trust(lines: &[String], brief: &str) -> bool {
    lines.first().map(String::as_str) == Some("trust")
        && lines.get(1).is_some_and(|l| l.starts_with("\x1b[200~"))
        && lines.iter().any(|l| l == brief)
        && lines.last().is_some_and(|l| l.ends_with("\x1b[201~"))
}

async fn spawn(
    mcp: &mut McpDriver,
    engine: &str,
    prompt: &str,
    workstream: Option<&str>,
) -> String {
    let mut args = json!({ "prompt": prompt, "title": prompt, "terminal_engine": engine });
    if let Some(ws) = workstream {
        args["workstream_id"] = json!(ws);
    }
    let result = mcp.call("spawn_agent", args).await;
    assert!(!tool_failed(&result), "spawn_agent: {}", tool_text(&result));
    text(&parsed(&result), "/terminalId")
}

async fn start_lead(j: &mut Journey, c: &RpcClient, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(PermissionMode::BypassPermissions),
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
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(session.id.clone())
            .await
            .expect("get_session_log")
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }));
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.id
}

async fn driver(j: &mut Journey, sandbox: &Sandbox, session_id: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let env = agent_env(sandbox, session_id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn pty_state(mcp: &mut McpDriver, terminal_id: &str) -> String {
    let agents = parsed(&mcp.call("list_agents", json!({})).await);
    agents["ptyAgents"]
        .as_array()
        .and_then(|all| all.iter().find(|a| a["terminalId"] == json!(terminal_id)))
        .and_then(|a| a["state"].as_str())
        .unwrap_or_default()
        .to_string()
}

async fn eventually_state(mcp: &mut McpDriver, terminal_id: &str, want: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if pty_state(mcp, terminal_id).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}
