//! A PTY claude child spawned at `default` with no stage launches with `--permission-mode
//! default`, and so does its restart resume: without the flag claude falls back to the user's own
//! `defaultMode`, which can outrank the spawner. A row stored with no mode resumes in its spawn mode.
//!
//! The caller is `goal_stub`'s claude stand-in driven through `hyprlayer-server mcp`; its PTY
//! child is `agent_stub`'s PTY claude.
#![cfg(unix)] // windows: not yet ported: its PTY stub agents are `#!/bin/sh` scripts

use std::collections::BTreeMap;
use std::time::Duration;

use hyprlayer_core::claude::memory::project_key;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    agent_env, env_var, install, launch_log, lines, set_engine, set_level, tool_text, type_line,
    McpDriver, PTY_CLAUDE,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
/// The resume waits for a client's environment, which the restart sends at once.
const RESUME_WAIT: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_child_mode() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("pty_child_mode", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Modes").await;
    let ws = text(&view, "/item/id");
    let worktree = text(&view, "/item/worktreePath");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    let lead = start_lead(&mut j, &c, &sandbox, &ws).await;
    let lead_env = agent_env(&sandbox, &lead);
    j.alias(env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&lead_env, false);
    mcp.initialize("2025-06-18").await;

    j.step("a default lead spawns a stageless claude child");
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "terminal_engine": "claude-code", "permission_mode": "default" }),
        )
        .await;
    let term = text(&parsed(&spawned), "/terminalId");
    j.alias(&term, "$PTY");
    let log = launch_log(&sandbox, &term);
    let idle = reaches(&c, &ws, &term, "idle").await;
    let argv = lines(&log.join("argv"));
    j.guard(
        "its claude launches with --permission-mode default, so the user's defaultMode can't outrank the lead",
        idle && flag_value(&argv, "--permission-mode").as_deref() == Some("default"),
        json!({ "idle": idle, "permissionMode": flag_value(&argv, "--permission-mode") }),
    );

    j.step("a restart resumes the busy child in place");
    let session = listed(&c, &ws, &term)
        .await
        .and_then(|a| a["providerSessionId"].as_str().map(str::to_string))
        .unwrap_or_default();
    j.alias(&session, "$PTY_SESSION");
    let transcripts = sandbox
        .home
        .join(".claude")
        .join("projects")
        .join(project_key(
            &dunce::canonicalize(&worktree)
                .expect("resolve the worktree")
                .to_string_lossy(),
        ));
    std::fs::create_dir_all(&transcripts).expect("create the transcript dir");
    std::fs::write(transcripts.join(format!("{session}.jsonl")), "{}\n")
        .expect("write a transcript");
    type_line(&c, &term, "hold").await;
    let working = reaches(&c, &ws, &term, "working").await;
    drop(mcp);
    let stopped = server.shutdown(&c).await;
    std::fs::remove_file(log.join("argv")).expect("clear the first launch's argv");
    let server = Server::start(&sandbox).await;
    let c = server.client();
    j.call(
        &c,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("HYPRLAYER_E2E".to_string(), "1".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    let relaunched = eventually(RESUME_WAIT, || log.join("argv").is_file()).await;
    let argv = lines(&log.join("argv"));
    let resumes = flag_value(&argv, "--resume").as_deref() == Some(session.as_str());
    j.guard(
        "the resume launches on --resume of its conversation with --permission-mode default",
        working
            && stopped.status.success()
            && relaunched
            && resumes
            && flag_value(&argv, "--permission-mode").as_deref() == Some("default"),
        json!({
            "working": working,
            "relaunched": relaunched,
            "resumesItsSession": resumes,
            "permissionMode": flag_value(&argv, "--permission-mode"),
        }),
    );

    j.step("a child stored before launches named their mode resumes with its spawn mode");
    let busy = reaches(&c, &ws, &term, "working").await || {
        type_line(&c, &term, "hold").await;
        reaches(&c, &ws, &term, "working").await
    };
    let stopped = server.shutdown(&c).await;
    let cleared = rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db"))
        .and_then(|db| {
            db.execute(
                "UPDATE pty_agents SET launch = json_set(launch, '$.permissionMode', json('null'))
                 WHERE terminal_id = ?1",
                [&term],
            )
        })
        .expect("clear the stored launch mode");
    std::fs::remove_file(log.join("argv")).expect("clear the resume's argv");
    let server = Server::start(&sandbox).await;
    let c = server.client();
    j.call(
        &c,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("HYPRLAYER_E2E".to_string(), "1".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    let relaunched = eventually(RESUME_WAIT, || log.join("argv").is_file()).await;
    let argv = lines(&log.join("argv"));
    j.guard(
        "with no mode stored, the resume still passes --permission-mode default",
        busy && stopped.status.success()
            && cleared == 1
            && relaunched
            && flag_value(&argv, "--permission-mode").as_deref() == Some("default"),
        json!({
            "busy": busy,
            "rowsCleared": cleared,
            "relaunched": relaunched,
            "permissionMode": flag_value(&argv, "--permission-mode"),
        }),
    );
    server.shutdown(&c).await;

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
    let done = || async {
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

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1).cloned())
}

async fn listed(c: &RpcClient, ws: &str, terminal: &str) -> Option<Value> {
    c.list_pty_agents(Some(ws.to_string()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find(|a| a.terminal_id == terminal)
        .and_then(|a| serde_json::to_value(a).ok())
}

async fn reaches(c: &RpcClient, ws: &str, terminal: &str, want: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let state = listed(c, ws, terminal)
            .await
            .and_then(|a| a["state"].as_str().map(str::to_string));
        if state.as_deref() == Some(want) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
