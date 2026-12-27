//! A spawner a person stopped stays stopped: neither its child's turn-end notice nor the child's
//! message_agent revives it. A person's resume lifts the stop.
//!
//! The lead and its child are `goal_stub`'s claude stand-in.

use std::collections::BTreeMap;
use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, CutBy, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, set_level, tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::{StreamRequest, StreamStartOpts};

const IO: Duration = Duration::from_secs(30);
/// How long a revive that must not come is given to show up anyway.
const QUIET: Duration = Duration::from_secs(4);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_person_stop() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("agent_person_stop", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &c, &project, "Stops").await,
        "/item/id",
    );
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    update_settings(&mut j, &c, |s| s.agent_control.max_live_children = 10).await;
    let lead = start_lead(&mut j, &c, &ws).await;
    let mut lead_mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN", "").await;

    j.step("the lead spawns a child, and hears its first turn end");
    let spawned = parsed(
        &lead_mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_CHILD", "title": "Child", "harness": "claude" }),
            )
            .await,
    );
    let child = text(&spawned, "/sessionId");
    j.alias(&child, "$CHILD");
    let ended = format!("Your agent \"Child\" (session {child}) finished its turn.");
    let heard = arrives(&c, &lead, &ended, 1, IO).await;
    j.guard(
        "the turn-end notice reaches the lead",
        heard,
        json!({ "heard": heard }),
    );
    let mut child_mcp = driver(&mut j, &sandbox, &child, "$CHILD_TOKEN", "").await;

    j.step("a person stops the lead");
    j.call(
        &c,
        Request::KillSession {
            session_id: lead.clone(),
        },
    )
    .await
    .expect("kill_session");
    let stopped = gone(&c, &lead).await;
    j.guard("the lead exits", stopped, json!({ "exited": stopped }));

    j.step("the child's next turn end leaves the lead stopped");
    j.call(
        &c,
        Request::SendUserMessage {
            session_id: child.clone(),
            text: "E2E_TURN_2".into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: None,
            base_rev: None,
        },
    )
    .await
    .expect("send to the child");
    let done = turns_done(&c, &child, 2).await;
    let revived = arrives(&c, &lead, &ended, 2, QUIET).await || live(&c, &lead).await;
    j.guard(
        "the child's turn ends, and the lead is neither revived nor sent the notice",
        done && !revived,
        json!({ "childTurnDone": done, "revived": revived }),
    );

    j.step("the child's message_agent to the lead is refused");
    let sent = child_mcp
        .call(
            "message_agent",
            json!({ "session_id": lead, "text": "E2E_PING_1" }),
        )
        .await;
    let refused = tool_failed(&sent) && tool_text(&sent).contains("a person stopped");
    let still = !live(&c, &lead).await;
    j.guard(
        "message_agent says a person stopped it, and the lead stays down",
        refused && still,
        json!({ "refused": refused, "stillStopped": still }),
    );

    j.step("a person resumes the lead, and the child's message reaches it");
    let first = launch_token(&sandbox, &lead);
    resume(&c, &lead).await;
    let sent = child_mcp
        .call(
            "message_agent",
            json!({ "session_id": lead, "text": "E2E_PING_2" }),
        )
        .await;
    let delivered = !tool_failed(&sent) && arrives(&c, &lead, "E2E_PING_2", 1, IO).await;
    j.guard(
        "the resumed lead takes the child's message",
        delivered,
        json!({ "delivered": delivered, "reply": tool_text(&sent) }),
    );

    j.step("Stop's kill leaves the lead revivable by its child");
    // The harness records its token after the message to it is already logged.
    eventually(IO, || launch_token(&sandbox, &lead) != first).await;
    let resumed = launch_token(&sandbox, &lead);
    j.call(
        &c,
        Request::ForceStopSession {
            session_id: lead.clone(),
        },
    )
    .await
    .expect("force_stop_session");
    let stopped = gone(&c, &lead).await;
    let sent = child_mcp
        .call(
            "message_agent",
            json!({ "session_id": lead, "text": "E2E_PING_STOP" }),
        )
        .await;
    let revived = !tool_failed(&sent) && arrives(&c, &lead, "E2E_PING_STOP", 1, IO).await;
    j.guard(
        "the lead exits, and the child's message_agent revives it",
        stopped && revived,
        json!({ "exited": stopped, "revived": revived, "reply": tool_text(&sent) }),
    );

    j.step("an agent's stop is logged as the agent's");
    let mut lead_mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN_2", &resumed).await;
    goal_stub::control_for(&sandbox, &child, "slow", "3");
    j.call(
        &c,
        Request::SendUserMessage {
            session_id: child.clone(),
            text: "E2E_TURN_3".into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: None,
            base_rev: None,
        },
    )
    .await
    .expect("send to the child");
    let working = |e: &SessionEvent| matches!(e, SessionEvent::AssistantText { text, .. } if text == "working");
    logs(&c, &child, 1, working).await;
    let stopped = lead_mcp
        .call("stop_agent", json!({ "session_id": child }))
        .await;
    let done = turns_done(&c, &child, 3).await;
    let causes: Vec<Option<CutBy>> = c
        .get_session_log(child.clone())
        .await
        .expect("get_session_log")
        .iter()
        .filter_map(|e| match e.event {
            SessionEvent::TurnDone { cut_by, .. } => Some(cut_by),
            _ => None,
        })
        .collect();
    j.guard(
        "only the turn the lead stopped names an agent",
        !tool_failed(&stopped) && done && causes == [None, None, Some(CutBy::Agent)],
        json!({ "turnDone": done, "cutBy": causes }),
    );

    j.step("an agent's kill still lets a message revive the session");
    let killed = lead_mcp
        .call("kill_agent", json!({ "session_id": child }))
        .await;
    let killed = !tool_failed(&killed) && gone(&c, &child).await;
    let sent = lead_mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_PING_3" }),
        )
        .await;
    let revived = !tool_failed(&sent) && arrives(&c, &child, "E2E_PING_3", 1, IO).await;
    j.guard(
        "the lead kills its child, and its message revives it",
        killed && revived,
        json!({ "killed": killed, "revived": revived, "reply": tool_text(&sent) }),
    );

    j.step("a goal from the lead does not revive a child a person stopped");
    j.call(
        &c,
        Request::KillSession {
            session_id: child.clone(),
        },
    )
    .await
    .expect("kill_session");
    let stopped = gone(&c, &child).await;
    let goal = lead_mcp
        .call(
            "start_goal",
            json!({
                "session_id": child,
                "condition": "E2E_GOAL_UP",
                "work_prompt": "Raise the counter.",
                "checks": [{ "kind": "evaluator" }],
            }),
        )
        .await;
    let refused = tool_failed(&goal) && tool_text(&goal).contains("a person stopped");
    let still = !live(&c, &child).await;
    j.guard(
        "start_goal says a person stopped it, and the child stays down",
        stopped && refused && still,
        json!({ "exited": stopped, "refused": refused, "stillStopped": still }),
    );

    j.step("a child's notice and /context leave a stop standing, and what a person writes ends it");
    let spawned = parsed(
        &lead_mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_HELPER", "title": "Helper", "harness": "claude" }),
            )
            .await,
    );
    let helper = text(&spawned, "/sessionId");
    j.alias(&helper, "$HELPER");
    let reported = format!("Your agent \"Helper\" (session {helper}) finished its turn.");
    let notice = "[from hyprlayer]";
    arrives(&c, &lead, &reported, 1, IO).await;
    settled(&c, &lead).await;
    cut(&mut j, &c, &sandbox, &lead, "E2E_CUT_1").await;
    goal_stub::control_for(&sandbox, &lead, "task-lands", "");
    let landed = turns(&c, &lead).await + 2;
    say(&mut j, &c, &lead, "/context").await;
    turns_done(&c, &lead, landed - 1).await;
    goal_stub::control(&sandbox, "release", "");
    let mut heard = vec![hooked(&sandbox, &lead, 1).await];
    turns_done(&c, &lead, landed).await;
    goal_stub::control_for(&sandbox, &lead, "task-lands", "0");
    cut(&mut j, &c, &sandbox, &lead, "E2E_CUT_2").await;
    heard.push(hooked(&sandbox, &lead, 2).await);
    say(&mut j, &c, &helper, "E2E_REPORT_2").await;
    heard.push(hooked(&sandbox, &lead, 3).await);
    settled(&c, &lead).await;
    say(&mut j, &c, &helper, "E2E_REPORT_3").await;
    heard.push(hooked(&sandbox, &lead, 4).await);
    settled(&c, &lead).await;
    say(&mut j, &c, &lead, "E2E_GO_ON").await;
    heard.push(hooked(&sandbox, &lead, 5).await);
    settled(&c, &lead).await;
    say(&mut j, &c, &helper, "E2E_REPORT_4").await;
    heard.push(hooked(&sandbox, &lead, 6).await);
    settled(&c, &lead).await;
    let heard: Vec<String> = heard
        .into_iter()
        .map(|line| line.unwrap_or_default())
        .collect();
    j.guard(
        "each turn a notice or a background task starts is reminded, until the person writes",
        heard
            == [
                "reminded <task-notification>".to_string(),
                "plain E2E_CUT_2".to_string(),
                format!("reminded {notice}"),
                format!("reminded {notice}"),
                "plain E2E_GO_ON".to_string(),
                format!("plain {notice}"),
            ],
        json!({ "prompts": heard }),
    );

    j.step("a child whose stop lands as the server stops is still reported, and a stopped lead not told to carry on");
    cut(&mut j, &c, &sandbox, &lead, "E2E_CUT_3").await;
    let (server, idle) =
        stop_as_a_stop_lands(&mut j, &sandbox, server, &lead, &helper, &reported, 5).await;
    let c = server.client();
    let woken = wake_after(&c, &lead, 1).await;
    j.guard(
        "the idle lead has the report, and its wake keeps the stop",
        idle && woken.contains(KEPT) && !woken.contains(CARRY_ON),
        json!({ "reported": idle, "keepsTheStop": woken.contains(KEPT), "carryOn": woken.contains(CARRY_ON) }),
    );
    settled(&c, &lead).await;
    resume(&c, &helper).await;
    goal_stub::control_for(&sandbox, &lead, "slow", "");
    let working = workings(&c, &lead).await;
    say(&mut j, &c, &lead, "E2E_BUSY").await;
    logs(&c, &lead, working + 1, is_working).await;
    let (server, busy) =
        stop_as_a_stop_lands(&mut j, &sandbox, server, &lead, &helper, &reported, 6).await;
    let c = server.client();
    let woken = wake_after(&c, &lead, 2).await;
    j.guard(
        "the busy lead has it after the restart, and carries on, as nobody stopped it",
        busy && woken.contains(CARRY_ON),
        json!({ "reported": busy, "carryOn": woken.contains(CARRY_ON) }),
    );
    j.finish();
}

const KEPT: &str = "do not start or go on with the stopped work";
const CARRY_ON: &str = "carry on";

async fn stop_as_a_stop_lands(
    j: &mut Journey,
    sandbox: &Sandbox,
    server: Server,
    lead: &str,
    helper: &str,
    reported: &str,
    count: usize,
) -> (Server, bool) {
    let c = server.client();
    goal_stub::control_for(sandbox, helper, "slow", "");
    goal_stub::control_for(sandbox, helper, "slow-stop", "500");
    goal_stub::control_for(sandbox, lead, "slow", "");
    let working = workings(&c, helper).await;
    say(j, &c, helper, "E2E_SLOW_STOP").await;
    logs(&c, helper, working + 1, is_working).await;
    c.interrupt_session(helper.to_string())
        .await
        .expect("interrupt_session");
    server.shutdown(&c).await;
    goal_stub::control_for(sandbox, helper, "slow", "0");
    goal_stub::control_for(sandbox, lead, "slow", "0");
    let server = Server::start(sandbox).await;
    let c = server.client();
    j.call(
        &c,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    let arrived = arrives(&c, lead, reported, count, IO).await;
    (server, arrived)
}

async fn wake_after(c: &RpcClient, id: &str, nth: usize) -> String {
    let wake = "hyprlayer restarted at";
    arrives(c, id, wake, nth, IO).await;
    log(c, id)
        .await
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::UserMessage { text, .. } if text.contains(wake) => Some(text),
            _ => None,
        })
        .nth(nth - 1)
        .unwrap_or_default()
}

async fn cut(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, id: &str, text: &str) {
    goal_stub::control_for(sandbox, id, "slow", "");
    let working = workings(c, id).await;
    let done = turns(c, id).await;
    say(j, c, id, text).await;
    logs(c, id, working + 1, is_working).await;
    c.interrupt_session(id.to_string())
        .await
        .expect("interrupt_session");
    turns_done(c, id, done + 1).await;
    goal_stub::control_for(sandbox, id, "slow", "0");
}

async fn say(j: &mut Journey, c: &RpcClient, id: &str, text: &str) {
    j.call(
        c,
        Request::SendUserMessage {
            session_id: id.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: None,
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
}

async fn resume(c: &RpcClient, id: &str) {
    c.open_session_stream(StreamRequest::ResumeSession {
        session_id: id.to_string(),
        model: None,
        effort: None,
        permission_mode: None,
        cursor: None,
        echo_user_messages: true,
        with_meta: false,
        all_partials: false,
    })
    .await
    .expect("resume the session");
}

async fn hooked(sandbox: &Sandbox, id: &str, nth: usize) -> Option<String> {
    eventually(IO, || goal_stub::hooks(sandbox, id).len() >= nth).await;
    goal_stub::hooks(sandbox, id).into_iter().nth(nth - 1)
}

async fn log(c: &RpcClient, id: &str) -> Vec<SessionEvent> {
    c.get_session_log(id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|entry| entry.event)
        .collect()
}

fn is_working(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::AssistantText { text, .. } if text == "working")
}

async fn workings(c: &RpcClient, id: &str) -> usize {
    log(c, id).await.iter().filter(|e| is_working(e)).count()
}

async fn turns(c: &RpcClient, id: &str) -> usize {
    log(c, id)
        .await
        .iter()
        .filter(|e| matches!(e, SessionEvent::TurnDone { .. }))
        .count()
}

async fn settled(c: &RpcClient, id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let ended = log(c, id)
            .await
            .iter()
            .rfind(|e| {
                matches!(
                    e,
                    SessionEvent::UserMessage { .. } | SessionEvent::TurnDone { .. }
                )
            })
            .is_some_and(|e| matches!(e, SessionEvent::TurnDone { .. }));
        if ended {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn launch_token(sandbox: &Sandbox, id: &str) -> String {
    env_var(&agent_env(sandbox, id), "HYPRLAYER_AGENT_TOKEN").to_string()
}

async fn arrives(c: &RpcClient, id: &str, needle: &str, count: usize, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        let seen = c
            .get_session_log(id.to_string())
            .await
            .expect("get_session_log")
            .iter()
            .filter(|e| matches!(&e.event, SessionEvent::UserMessage { text, .. } if text.contains(needle)))
            .count();
        if seen >= count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn live(c: &RpcClient, id: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == id)
}

async fn gone(c: &RpcClient, id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if !live(c, id).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn turns_done(c: &RpcClient, id: &str, turns: usize) -> bool {
    logs(c, id, turns, |e| matches!(e, SessionEvent::TurnDone { .. })).await
}

async fn logs(c: &RpcClient, id: &str, count: usize, what: impl Fn(&SessionEvent) -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(id.to_string())
            .await
            .map(|log| log.iter().filter(|e| what(&e.event)).count() >= count)
            .unwrap_or(false);
        if done {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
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
    turns_done(c, &session.id, 1).await;
    session.id
}

/// An MCP client on `id`'s token, once it has one other than `spent`.
async fn driver(
    j: &mut Journey,
    sandbox: &Sandbox,
    id: &str,
    alias: &str,
    spent: &str,
) -> McpDriver {
    eventually(IO, || {
        let env = agent_env(sandbox, id);
        let token = env_var(&env, "HYPRLAYER_AGENT_TOKEN");
        !token.is_empty() && token != spent
    })
    .await;
    let env = agent_env(sandbox, id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), alias);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

fn parsed(result: &Value) -> Value {
    if tool_failed(result) {
        return json!({ "error": tool_text(result) });
    }
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}
