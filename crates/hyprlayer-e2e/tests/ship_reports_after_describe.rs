use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{SessionEvent, pipeline};
use hyprlayer_e2e::agent_stub::{McpDriver, agent_env, env_var, set_level, tool_text};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control, control_for};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;

const IO: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(4);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ship_reports_after_describe() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("ship_reports_after_describe", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Ship").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    j.step("the project's Lead starts");
    let lead = j
        .call(
            &c,
            Request::MessageLead {
                project_path: project.clone(),
                text: "E2E_LEAD".into(),
            },
        )
        .await
        .expect("message_lead");
    let lead = lead.as_str().unwrap_or_default().to_string();
    j.alias(&lead, "$LEAD");
    turns_done(&c, &lead, 1).await;
    // WHY: goal_claude reads a session's own control first; "0" matches none of the Lead's turns.
    control_for(&sandbox, &lead, "hold", "0");
    control(&sandbox, "hold", "2");
    let env = lead_env(&sandbox, &lead).await;
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;

    j.step("the Lead spawns a ship child, whose describe turn is held");
    let spawned = parsed(
        &mcp.call(
            "spawn_agent",
            json!({
                "prompt": "E2E_SHIP",
                "title": "Ship",
                "stage": "ship",
                "harness": "claude",
                "workstream_id": ws,
            }),
        )
        .await,
    );
    let ship = text(&spawned, "/sessionId");
    j.alias(&ship, "$SHIP");
    let ended = format!("Your agent \"Ship\" (session {ship}) finished its turn. Its report:\n\n");
    let describing = eventually_async(|| async {
        user_turns(&c, &ship)
            .await
            .iter()
            .any(|t| t == pipeline::SHIP_DESCRIBE_PROMPT)
    })
    .await;
    let early = arrives(&c, &lead, &ended, 1, QUIET).await;
    let waited = parsed(
        &mcp.call(
            "wait_agent",
            json!({ "session_id": ship, "until": "idle", "timeout_sec": 1 }),
        )
        .await,
    );
    j.guard(
        "the server sends /describe_pr, and the Lead hears nothing while that turn runs",
        describing && !early && waited["state"] == json!("working"),
        json!({
            "spawned": spawned.get("error").cloned().unwrap_or(json!("ok")),
            "describeSent": describing,
            "earlyReport": early,
            "waitState": waited["state"],
        }),
    );

    j.step("the describe turn ends and its reply is the one report");
    std::fs::write(sandbox.root.join("goal-control").join("release"), "")
        .expect("release the describe turn");
    let described = turns_done(&c, &ship, 2).await;
    let reported = arrives(&c, &lead, &ended, 1, IO).await;
    let reply = last_reply(&c, &ship).await;
    let carries = notices(&c, &lead, &ended)
        .await
        .first()
        .is_some_and(|n| reply.as_deref().is_some_and(|r| n.ends_with(r)));
    let once = !arrives(&c, &lead, &ended, 2, QUIET).await;
    j.guard(
        "one notice reaches the Lead, carrying the describe turn's reply",
        described && reported && carries && once,
        json!({
            "describeDone": described,
            "reported": reported,
            "carriesTheDescribeReply": carries,
            "once": once,
        }),
    );
    j.finish();
}

async fn lead_env(sandbox: &Sandbox, session_id: &str) -> Vec<(String, String)> {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    agent_env(sandbox, session_id)
}

async fn arrives(c: &RpcClient, session: &str, needle: &str, count: usize, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        if notices(c, session, needle).await.len() >= count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn eventually_async<F, Fut>(check: F) -> bool
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn user_turns(c: &RpcClient, session: &str) -> Vec<String> {
    c.get_session_log(session.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

async fn notices(c: &RpcClient, session: &str, needle: &str) -> Vec<String> {
    user_turns(c, session)
        .await
        .into_iter()
        .filter(|t| t.contains(needle))
        .collect()
}

async fn last_reply(c: &RpcClient, session_id: &str) -> Option<String> {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .rev()
        .find_map(|e| match e.event {
            SessionEvent::AssistantText {
                text,
                parent_id: None,
                ..
            } => Some(text),
            _ => None,
        })
}

async fn turns_done(c: &RpcClient, session_id: &str, turns: usize) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(session_id.to_string())
            .await
            .map(|log| {
                log.iter()
                    .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
                    .count()
                    >= turns
            })
            .unwrap_or(false);
        if done {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result))
        .unwrap_or_else(|_| json!({ "error": tool_text(result) }))
}
