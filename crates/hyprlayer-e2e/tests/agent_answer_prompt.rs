//! A spawner reads and answers its composer child's permission asks and questions: within its own
//! mode's ceiling, first answer wins against the person, the child's log names who answered, and
//! nobody else's session is open to it.
//!
//! The lead and its child are `goal_stub`'s claude stand-in.
#![cfg(unix)] // windows: not yet ported: the agent faces run through Unix sockets

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{agent_env, env_var, set_level, tool_failed, tool_text, McpDriver};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control_for};
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_answer_prompt() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("agent_answer_prompt", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    // Resolution rows reach only a client that announced it decodes them.
    j.call(
        &c,
        Request::AnnounceClient {
            client_id: "e2e-desktop".into(),
            device: "e2e".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Answers").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let lead = start(&mut j, &c, &ws, "Lead", None).await;
    j.alias(&lead, "$LEAD");
    let mut mcp = driver(&mut j, &sandbox, &lead).await;

    j.step("the lead spawns a composer child");
    let spawned = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_CHILD", "title": "Child", "harness": "claude" }),
        )
        .await,
    );
    let child = text(&spawned, "/sessionId");
    j.alias(&child, "$CHILD");
    let done = turns_done(&c, &child, 1).await;
    j.guard(
        "the child is a session and finishes its first turn",
        !child.is_empty() && done,
        json!({ "sessionId": !child.is_empty(), "firstTurnDone": done }),
    );

    j.step("read_prompt shows the child's pending permission ask");
    let asked = ask(&sandbox, &c, &mut mcp, &child, 2, "ask").await;
    let read = parsed(
        &mcp.call("read_prompt", json!({ "session_id": child }))
            .await,
    );
    let prompts = read["prompts"].clone();
    j.guard(
        "one Bash permission prompt with its request id and input",
        asked
            && prompts.as_array().map(Vec::len) == Some(1)
            && prompts[0]["kind"] == json!("permission")
            && prompts[0]["requestId"] == json!("perm-2")
            && prompts[0]["tool"] == json!("Bash")
            && text(&prompts[0], "/input").contains("echo hi"),
        json!({ "asked": asked, "prompts": prompts, "error": read.get("error") }),
    );

    j.step("refusals: above the ceiling, an unknown id, and a permission sent as a question");
    let allow = |request_id: &str, allow: bool| json!({ "session_id": child, "request_id": request_id, "allow": allow });
    let above = tool_text(&mcp.call("answer_prompt", allow("perm-2", true)).await);
    let unknown = tool_text(&mcp.call("answer_prompt", allow("perm-99", false)).await);
    let as_question = tool_text(
        &mcp.call(
            "answer_question",
            json!({ "session_id": child, "request_id": "perm-2", "answers": { "Ship it?": "Yes" } }),
        )
        .await,
    );
    let unknown_question = tool_text(
        &mcp.call(
            "answer_question",
            json!({ "session_id": child, "request_id": "q-99", "answers": { "Ship it?": "Yes" } }),
        )
        .await,
    );
    let open = pending(&c, &child, "perm-2").await;
    j.guard(
        "a default-mode lead can't approve; perm-99 and q-99 don't exist; answer_question won't approve a permission; the ask stays open",
        above.starts_with("agent_control_denied")
            && unknown.starts_with("prompt_not_found")
            && as_question.starts_with("prompt_not_found")
            && unknown_question.starts_with("prompt_not_found")
            && open,
        json!({ "aboveCeiling": code(&above), "unknown": code(&unknown), "permissionAsQuestion": code(&as_question), "unknownQuestion": code(&unknown_question), "stillOpen": open }),
    );

    j.step("an auto-mode lead approves, and the child's log names it");
    set_mode(&mut j, &c, &lead, PermissionMode::Auto).await;
    let yes = mcp.call("answer_prompt", allow("perm-2", true)).await;
    let resolved = resolution(&c, &child, "perm-2").await;
    let again = tool_text(&mcp.call("answer_prompt", allow("perm-2", true)).await);
    let finished = turns_done(&c, &child, 2).await;
    j.guard(
        "the ask resolves allowed by the lead's agent ref, the turn ends, and a second answer is already answered",
        !tool_failed(&yes)
            && resolved["allow"] == json!(true)
            && resolved["by"] == lead_ref(&lead)
            && finished
            && again.starts_with("prompt_answered"),
        json!({ "answered": tool_text(&yes), "allow": resolved["allow"], "by": resolved["by"], "turnDone": finished, "again": code(&again) }),
    );

    j.step("the person answers first, and the lead hears it was already answered");
    ask(&sandbox, &c, &mut mcp, &child, 3, "ask").await;
    j.call(
        &c,
        Request::RespondPermission {
            session_id: child.clone(),
            request_id: "perm-3".into(),
            allow: true,
            message: None,
        },
    )
    .await
    .expect("respond_permission");
    let late = tool_text(&mcp.call("answer_prompt", allow("perm-3", false)).await);
    let resolved = resolution(&c, &child, "perm-3").await;
    j.guard(
        "the person's allow stands with no agent named, and the lead's deny is refused as already answered",
        late.starts_with("prompt_answered")
            && resolved["allow"] == json!(true)
            && resolved["by"].is_null(),
        json!({ "late": code(&late), "allow": resolved["allow"], "by": resolved["by"] }),
    );
    turns_done(&c, &child, 3).await;

    j.step("the lead denies, and the child's log names it");
    ask(&sandbox, &c, &mut mcp, &child, 4, "ask").await;
    let no = mcp
        .call(
            "answer_prompt",
            json!({ "session_id": child, "request_id": "perm-4", "allow": false, "message": "not now" }),
        )
        .await;
    let resolved = resolution(&c, &child, "perm-4").await;
    j.guard(
        "the ask resolves denied by the lead",
        !tool_failed(&no) && resolved["allow"] == json!(false) && resolved["by"] == lead_ref(&lead),
        json!({ "answered": tool_text(&no), "allow": resolved["allow"], "by": resolved["by"] }),
    );
    turns_done(&c, &child, 4).await;

    j.step("the lead reads and answers the child's question");
    ask(&sandbox, &c, &mut mcp, &child, 5, "ask-question").await;
    let read = parsed(
        &mcp.call("read_prompt", json!({ "session_id": child }))
            .await,
    );
    let question = read["prompts"][0].clone();
    let wrong_tool = tool_text(&mcp.call("answer_prompt", allow("q-5", true)).await);
    let answered = mcp
        .call(
            "answer_question",
            json!({ "session_id": child, "request_id": "q-5", "answers": { "Ship it?": "No" } }),
        )
        .await;
    let closed = answered_by(&c, &child, "q-5").await;
    j.guard(
        "the question reads with its options; answer_prompt points at answer_question; answer_question closes it in the lead's name",
        question["kind"] == json!("question")
            && question["requestId"] == json!("q-5")
            && question["questions"][0]["question"] == json!("Ship it?")
            && wrong_tool.starts_with("prompt_not_found")
            && !tool_failed(&answered)
            && closed == lead_ref(&lead),
        json!({ "kind": question["kind"], "question": question["questions"][0]["question"], "answerPrompt": code(&wrong_tool), "answered": tool_text(&answered), "by": closed }),
    );
    turns_done(&c, &child, 5).await;

    j.step("a session the person started is not the lead's to read or answer");
    let own = start(&mut j, &c, &ws, "Mine", Some(&sandbox)).await;
    j.alias(&own, "$PERSONS");
    let asking = pending(&c, &own, "perm-1").await;
    let read = tool_text(&mcp.call("read_prompt", json!({ "session_id": own })).await);
    let answer = tool_text(
        &mcp.call(
            "answer_prompt",
            json!({ "session_id": own, "request_id": "perm-1", "allow": false }),
        )
        .await,
    );
    let question = tool_text(
        &mcp.call(
            "answer_question",
            json!({ "session_id": own, "request_id": "perm-1", "answers": {} }),
        )
        .await,
    );
    let open = pending(&c, &own, "perm-1").await;
    j.guard(
        "read_prompt, answer_prompt and answer_question on the person's session are refused, and its ask stays open",
        asking
            && read.starts_with("agent_control_denied")
            && answer.starts_with("agent_control_denied")
            && question.starts_with("agent_control_denied")
            && open,
        json!({ "asking": asking, "read": code(&read), "answer": code(&answer), "question": code(&question), "stillOpen": open }),
    );
    j.finish();
}

/// A claude session titled `title`, launched to its first turn's end; with `ask_from`, that turn asks.
async fn start(
    j: &mut Journey,
    c: &RpcClient,
    ws: &str,
    title: &str,
    ask_from: Option<&Sandbox>,
) -> String {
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
    if let Some(sandbox) = ask_from {
        control_for(sandbox, &session.id, "ask", "1");
    }
    j.call(
        c,
        Request::SetSessionTitle {
            session_id: session.id.clone(),
            title: Some(title.into()),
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
    if ask_from.is_none() {
        turns_done(c, &session.id, 1).await;
    }
    session.id
}

/// The MCP face under the lead's launch env, initialized.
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

async fn set_mode(j: &mut Journey, c: &RpcClient, session_id: &str, mode: PermissionMode) {
    j.call(
        c,
        Request::SetSessionPermissionMode {
            session_id: session_id.to_string(),
            mode: Some(mode),
        },
    )
    .await
    .expect("set_session_permission_mode");
}

/// Messages the child so its turn `turn` raises `control`'s ask; true once the ask is in its log.
async fn ask(
    sandbox: &Sandbox,
    c: &RpcClient,
    mcp: &mut McpDriver,
    child: &str,
    turn: u32,
    control: &str,
) -> bool {
    control_for(sandbox, child, control, &turn.to_string());
    mcp.call(
        "message_agent",
        json!({ "session_id": child, "text": format!("E2E_TURN_{turn}") }),
    )
    .await;
    let id = match control {
        "ask" => format!("perm-{turn}"),
        _ => format!("q-{turn}"),
    };
    pending(c, child, &id).await
}

async fn log(c: &RpcClient, session_id: &str) -> Vec<Value> {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|e| serde_json::to_value(e.event).unwrap_or(Value::Null))
        .collect()
}

/// Polls the log until `found` picks an event out of it.
async fn find(c: &RpcClient, session_id: &str, found: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if let Some(event) = log(c, session_id).await.into_iter().find(&found) {
            return event;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Value::Null
}

/// The ask is in the log and nothing has resolved it.
async fn pending(c: &RpcClient, session_id: &str, request_id: &str) -> bool {
    let asked = !find(c, session_id, |e| {
        matches!(e["kind"].as_str(), Some("permissionAsk" | "questionAsk"))
            && e["requestId"] == json!(request_id)
    })
    .await
    .is_null();
    asked
        && !log(c, session_id).await.iter().any(|e| {
            matches!(
                e["kind"].as_str(),
                Some("permissionResolved" | "questionAnswered")
            ) && e["requestId"] == json!(request_id)
        })
}

async fn resolution(c: &RpcClient, session_id: &str, request_id: &str) -> Value {
    find(c, session_id, |e| {
        e["kind"] == json!("permissionResolved") && e["requestId"] == json!(request_id)
    })
    .await
}

async fn answered_by(c: &RpcClient, session_id: &str, request_id: &str) -> Value {
    find(c, session_id, |e| {
        e["kind"] == json!("questionAnswered") && e["requestId"] == json!(request_id)
    })
    .await["by"]
        .clone()
}

async fn turns_done(c: &RpcClient, session_id: &str, turns: usize) -> bool {
    eventually_async(|| async {
        c.get_session_log(session_id.to_string())
            .await
            .map(|log| {
                log.iter()
                    .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
                    .count()
                    >= turns
            })
            .unwrap_or(false)
    })
    .await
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

fn lead_ref(lead: &str) -> Value {
    json!({ "clientId": format!("agent:{lead}"), "device": "Lead" })
}

fn parsed(result: &Value) -> Value {
    if tool_failed(result) {
        return json!({ "error": tool_text(result) });
    }
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// A refusal's code, the part before `: `.
fn code(refusal: &str) -> &str {
    refusal.split(':').next().unwrap_or_default()
}
