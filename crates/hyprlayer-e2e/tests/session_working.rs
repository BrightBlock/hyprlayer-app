//! A desktop watching nothing in workstream B still hears B's agent-spawned session start and end
//! its turn, and B leaving the list when an agent archives it: what a sidebar row's dot and the
//! list read without a click.
//!
//! The agents are `goal_stub`'s claude stand-in, driven through `hyprlayer-server mcp`.
#![cfg(unix)] // windows: its stub agents are POSIX

use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{agent_env, env_var, set_level, tool_failed, tool_text, McpDriver};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control};
use hyprlayer_e2e::{
    events_until, eventually, json, text, Journey, Request, RuntimeEvent, Sandbox, Server, Value,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_working() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("session_working", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut rx = c.take_events().expect("the desktop's runtime events");
    j.call(
        &c,
        Request::AnnounceClient {
            client_id: "desktop-a".into(),
            device: "device-a".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let ws_a = text(
        &create_workstream(&mut j, &c, &project, "Lead home").await,
        "/item/id",
    );
    let ws_b = text(
        &create_workstream(&mut j, &c, &project, "Stack").await,
        "/item/id",
    );
    j.alias(&ws_a, "$WS_A");
    j.alias(&ws_b, "$WS_B");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let lead = start_lead(&mut j, &c, &ws_a).await;
    let mut mcp = driver(&sandbox, &lead).await;
    while rx.try_recv().is_ok() {}

    j.step("A's agent spawns a session in B that holds its turn open");
    control(&sandbox, "hold", "");
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "E2E_BUILD", "title": "Builder", "workstream_id": ws_b }),
        )
        .await;
    let child = text(&parsed(&spawned), "/sessionId");
    j.alias(&child, "$CHILD");
    let started = working_events(&mut rx, &child, true).await;
    let registry_on = registry_working(&c, &child).await;
    j.guard(
        "the spawn lands in B",
        !tool_failed(&spawned) && session_in(&c, &ws_b, &child).await,
        json!({ "spawned": !tool_failed(&spawned) }),
    );
    j.guard(
        "the unwatching desktop hears B's turn open, and the registry reads it working",
        started.contains(&(ws_b.clone(), true)) && registry_on == Some(true),
        json!({ "working": started, "registry": registry_on }),
    );

    j.step("the held turn ends");
    control(&sandbox, "release", "");
    let ended = working_events(&mut rx, &child, false).await;
    let registry_off = registry_working(&c, &child).await;
    clear(&sandbox, "hold");
    j.guard(
        "the desktop hears B's turn close, and the registry reads it idle",
        ended.contains(&(ws_b.clone(), false)) && registry_off == Some(false),
        json!({ "working": ended, "registry": registry_off }),
    );

    j.step("A's agent archives B");
    let archived = mcp
        .call("archive_workstream", json!({ "workstream_id": ws_b }))
        .await;
    let changed = |e: &RuntimeEvent| matches!(e, RuntimeEvent::WorkstreamsChanged { project_path } if *project_path == project);
    let heard = events_until(&mut rx, IO, changed).await.iter().any(changed);
    let listed = c
        .list_all_workstreams()
        .await
        .expect("list_all_workstreams")
        .iter()
        .any(|w| w.item.id == ws_b);
    j.guard(
        "the desktop hears WorkstreamsChanged and B leaves the list",
        !tool_failed(&archived) && heard && !listed,
        json!({ "archived": !tool_failed(&archived), "heard": heard, "listed": listed }),
    );
    j.finish();
}

/// A titled, launched Lead-home session, through its first turn.
async fn start_lead(j: &mut Journey, c: &RpcClient, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$LEAD");
    j.call(
        c,
        Request::SetSessionTitle {
            session_id: session.id.clone(),
            title: Some("Lead".into()),
        },
    )
    .await
    .expect("set_session_title");
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let id = session.id.clone();
    let turn_done = || async {
        c.get_session_log(id.clone()).await.is_ok_and(|log| {
            log.iter()
                .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
        })
    };
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline && !turn_done().await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.id
}

async fn driver(sandbox: &Sandbox, session_id: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let mut mcp = McpDriver::start(&agent_env(sandbox, session_id), false);
    mcp.initialize("2025-06-18").await;
    mcp
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// Every `SessionWorking` for `session_id` until one reads `until`, as (workstream, working).
async fn working_events(
    rx: &mut tokio::sync::mpsc::Receiver<RuntimeEvent>,
    session_id: &str,
    until: bool,
) -> Vec<(String, bool)> {
    let about = |e: &RuntimeEvent| match e {
        RuntimeEvent::SessionWorking {
            session_id: s,
            workstream_id,
            working,
        } if s == session_id => Some((workstream_id.clone(), *working)),
        _ => None,
    };
    events_until(rx, IO, |e| about(e).is_some_and(|(_, w)| w == until))
        .await
        .iter()
        .filter_map(about)
        .collect()
}

async fn registry_working(c: &RpcClient, session_id: &str) -> Option<bool> {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .into_iter()
        .find(|a| a.session.id == session_id)
        .map(|a| a.session.working)
}

async fn session_in(c: &RpcClient, ws: &str, session_id: &str) -> bool {
    c.list_sessions(ws.to_string())
        .await
        .is_ok_and(|rows| rows.iter().any(|s| s.id == session_id))
}
