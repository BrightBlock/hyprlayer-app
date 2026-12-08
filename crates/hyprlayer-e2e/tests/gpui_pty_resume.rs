//! A Lead's PTY agent across a server restart in the GPUI client: the open tab, left on the ended
//! process, follows the one the Lead's message resumes under the same terminal id, and its Restart
//! relaunches the agent in place, kept under its spawner. The Lead is `goal_stub`'s claude through `hyprlayer-server mcp`; its child
//! is `agent_stub`'s PTY claude. Needs `--features gpui`.
#![cfg(unix)] // windows: not yet ported: its stub agents are `#!/bin/sh` scripts in a PTY

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::claude::memory::project_key;
use hyprlayer_core::models::{
    AgentCaller, AgentControlLevel, PermissionMode, PtyAgent, PtyAgentState,
};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{
    agent_env, env_var, install, launch_log, lines, set_engine, set_level, tool_failed, tool_text,
    type_line, McpDriver, PTY_CLAUDE,
};
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::{StreamRequest, StreamStartOpts};

const SETTLE: Duration = Duration::from_secs(30);
/// The resume waits for a client's environment.
const RESUME_WAIT: Duration = Duration::from_secs(60);
const EXITED: &str = "[agent exited]";

#[test]
fn gpui_pty_resume() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("gpui_pty_resume", &sandbox);
    let (server, client) = io.handle().block_on(boot(&mut j, &sandbox));
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Resume"));
    let ws = text(&view, "/item/id");
    let worktree = text(&view, "/item/worktreePath");
    j.alias(&ws, "$WS");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    io.handle()
        .block_on(set_engine(&mut j, &client, "claude-code", &pty_claude, &[]));

    j.step("a Lead spawns a PTY claude");
    let lead = io
        .handle()
        .block_on(start_lead(&mut j, &client, &sandbox, &ws));
    let lead_env = agent_env(&sandbox, &lead);
    j.alias(env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let term = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&lead_env, false);
        mcp.initialize("2025-06-18").await;
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({ "terminal_engine": "claude-code", "permission_mode": "default" }),
            )
            .await;
        let parsed: Value = serde_json::from_str(&tool_text(&spawned)).unwrap_or(Value::Null);
        text(&parsed, "/terminalId")
    });
    j.alias(&term, "$PTY");
    let log = launch_log(&sandbox, &term);
    let idle = io
        .handle()
        .block_on(until(|| state_is(&client, &term, PtyAgentState::Idle)));
    let session = io
        .handle()
        .block_on(agent(&client, &term))
        .and_then(|a| a.provider_session_id)
        .unwrap_or_default();
    j.alias(&session, "$PTY_SESSION");
    // `claude --resume` needs the conversation on disk.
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
    j.guard(
        "the child is idle with a conversation",
        idle && !session.is_empty(),
        json!({ "idle": idle }),
    );

    j.step("the workstream shows the child in an attached tab");
    let key = format!("attach@{term}");
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    let opened = shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row);
    let attached = shell.wait(SETTLE, |d| tab(d, &key).is_some()).0 && select(&mut shell, &key);
    let (shows, d) = shell.wait(SETTLE, |d| screen_has(d, &key, "Try \"work\""));
    j.guard(
        "its tab shows the running agent",
        opened && attached && shows,
        json!({ "view": view_state(&d, &key) }),
    );

    j.step("after a server restart the idle child stays stopped, and its open tab shows it ended");
    let stopped = io.handle().block_on(server.shutdown(&client));
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let (server, client) = io.handle().block_on(boot(&mut j, &sandbox));
    // Retry skips the paced wait, as a person does.
    let retried = shell
        .wait(SETTLE, |d| {
            painted(d, "recovery-retry") || d["connection"]["state"] == "connected"
        })
        .0
        && (!painted(&shell.dump(), "recovery-retry") || shell.click("recovery-retry"));
    let listed = io.handle().block_on(async {
        client
            .list_stopped_pty_agents()
            .await
            .is_ok_and(|v| v.iter().any(|a| a.terminal_id == term))
    });
    let (ended, d) = shell.wait(SETTLE, |d| {
        tab(d, &key).is_some_and(|t| !t["view"]["exited"].is_null())
    });
    j.guard(
        "the child is listed stopped and its tab shows the process ended",
        stopped.status.success() && lost && retried && listed && ended,
        json!({ "lost": lost, "retried": retried, "stopped": listed, "view": view_state(&d, &key) }),
    );

    j.step("the Lead's message resumes the child in place, and the open tab follows it");
    std::fs::remove_file(log.join("argv")).expect("clear the first launch's argv");
    let old_token = env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN").to_string();
    // A restart left the Lead down; resuming it mints a fresh token.
    let _lead_stream = io
        .handle()
        .block_on(client.open_session_stream(StreamRequest::ResumeSession {
            session_id: lead.clone(),
            model: None,
            effort: None,
            permission_mode: None,
            cursor: None,
            echo_user_messages: true,
            with_meta: false,
            all_partials: false,
        }))
        .expect("resume the Lead");
    let lead_env = io.handle().block_on(async {
        let mut env = agent_env(&sandbox, &lead);
        let deadline = tokio::time::Instant::now() + SETTLE;
        while env_var(&env, "HYPRLAYER_AGENT_TOKEN") == old_token
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
            env = agent_env(&sandbox, &lead);
        }
        env
    });
    j.alias(env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN_2");
    let sent = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&lead_env, false);
        mcp.initialize("2025-06-18").await;
        let result = mcp
            .call(
                "message_agent",
                json!({ "terminal_id": term, "text": "carry on" }),
            )
            .await;
        !tool_failed(&result)
    });
    let resumed = io.handle().block_on(eventually(RESUME_WAIT, || {
        flag(&lines(&log.join("argv")), "--resume").as_ref() == Some(&session)
    }));
    let relaunched = log.join("argv").is_file();
    let back = io
        .handle()
        .block_on(until_within(RESUME_WAIT, || live(&client, &term)));
    j.guard(
        "the child is live again under the same id, on --resume of its conversation",
        sent && relaunched && resumed && back,
        json!({ "sent": sent, "relaunched": relaunched, "resumed": resumed, "back": back }),
    );
    let (ready, _) = shell.wait(SETTLE, |d| {
        screen_has(d, &key, "Try \"work\"")
            && !screen_has(d, &key, "line 29")
            && tab(d, &key).is_some_and(|t| t["view"]["exited"].is_null())
    });
    if ready {
        io.handle().block_on(type_line(&client, &term, "stream"));
    }
    let (follows, d) = shell.wait(SETTLE, |d| {
        ready && screen_has(d, &key, "line 29") && !screen_has(d, &key, EXITED)
    });
    j.guard(
        "the tab shows the resumed process's output, not the old one's exit",
        follows,
        json!({ "view": view_state(&d, &key) }),
    );

    j.step("Restart relaunches the child in place, still under its Lead");
    std::fs::remove_file(log.join("argv")).expect("clear the resume's argv");
    let pressed = select(&mut shell, &key)
        && shell.wait(SETTLE, |d| painted(d, "status:restart")).0
        && shell.click("status:restart");
    let resumed = io.handle().block_on(eventually(RESUME_WAIT, || {
        flag(&lines(&log.join("argv")), "--resume").as_ref() == Some(&session)
    }));
    let relaunched = log.join("argv").is_file();
    let kept = io.handle().block_on(until(|| async {
        agent(&client, &term).await.is_some_and(|a| {
            !matches!(a.state, PtyAgentState::Exited | PtyAgentState::Starting)
                && a.spawned_by
                    == Some(AgentCaller::Session {
                        session_id: lead.clone(),
                    })
        })
    }));
    let toast = shell.dump()["shell"]["toast"].clone();
    j.guard(
        "Restart is taken: the same terminal relaunches on --resume, still spawned by the Lead",
        pressed && relaunched && resumed && kept && toast["bad"] != json!(true),
        json!({
            "pressed": pressed,
            "relaunched": relaunched,
            "resumed": resumed,
            "keptUnderLead": kept,
            "toast": toast["message"],
        }),
    );
    // The server can list the process before the tab has attached to its new stream.
    let (ready, _) = shell.wait(SETTLE, |d| {
        screen_has(d, &key, "Try \"work\"")
            && !screen_has(d, &key, "line 29")
            && tab(d, &key).is_some_and(|t| t["view"]["exited"].is_null())
    });
    if ready {
        io.handle().block_on(type_line(&client, &term, "stream"));
    }
    let (follows, d) = shell.wait(SETTLE, |d| {
        ready && screen_has(d, &key, "line 29") && !screen_has(d, &key, EXITED)
    });
    j.guard(
        "the tab shows the relaunched process",
        follows,
        json!({ "view": view_state(&d, &key) }),
    );

    shell.quit();
    let stop = io.handle().block_on(server.shutdown(&client));
    j.guard(
        "the server stops cleanly",
        stop.status.success(),
        json!({ "exit": stop.status.code() }),
    );
    j.finish();
}

fn tabs(dump: &Value) -> impl Iterator<Item = &Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
}

fn tab<'a>(dump: &'a Value, key: &str) -> Option<&'a Value> {
    tabs(dump).find(|t| t["key"].as_str() == Some(key))
}

fn screen_has(dump: &Value, key: &str, needle: &str) -> bool {
    tab(dump, key)
        .and_then(|t| t["view"]["screen"].as_array())
        .is_some_and(|rows| {
            rows.iter()
                .any(|r| r.as_str().is_some_and(|r| r.contains(needle)))
        })
}

/// What the golden keeps of a tab's view: whether it ended or failed.
fn view_state(dump: &Value, key: &str) -> Value {
    let view = tab(dump, key).map(|t| &t["view"]);
    json!({
        "exited": view.map(|v| !v["exited"].is_null()),
        "error": view.map(|v| !v["error"].is_null()),
    })
}

fn select(shell: &mut Shell, key: &str) -> bool {
    let id = tab(&shell.dump(), key).and_then(|t| t["id"].as_u64());
    id.is_some_and(|id| shell.show_tab(id as u32))
}

fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == name)
        .and_then(|i| argv.get(i + 1).cloned())
}

async fn boot(j: &mut Journey, sandbox: &Sandbox) -> (Server, Arc<RpcClient>) {
    let server = Server::start(sandbox).await;
    let client = server.client();
    j.call(
        &client,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("HYPRLAYER_E2E".to_string(), "1".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    (server, client)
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
    until(|| async {
        c.get_session_log(session.id.clone())
            .await
            .is_ok_and(|log| {
                log.iter()
                    .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
            })
    })
    .await;
    eventually(SETTLE, || {
        !env_var(&agent_env(sandbox, &session.id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    session.id
}

async fn agent(client: &RpcClient, terminal: &str) -> Option<PtyAgent> {
    client
        .list_pty_agents(None)
        .await
        .ok()?
        .into_iter()
        .find(|a| a.terminal_id == terminal)
}

async fn state_is(client: &RpcClient, terminal: &str, want: PtyAgentState) -> bool {
    agent(client, terminal)
        .await
        .is_some_and(|a| a.state == want)
}

/// Running again: listed, and past its launch.
async fn live(client: &RpcClient, terminal: &str) -> bool {
    agent(client, terminal)
        .await
        .is_some_and(|a| !matches!(a.state, PtyAgentState::Exited | PtyAgentState::Starting))
}

async fn until<F: std::future::Future<Output = bool>>(check: impl Fn() -> F) -> bool {
    until_within(SETTLE, check).await
}

async fn until_within<F: std::future::Future<Output = bool>>(
    within: Duration,
    check: impl Fn() -> F,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
