//! A spawner a person stopped stays stopped: neither its child's turn-end notice nor the child's
//! message_agent revives it. A person's resume lifts the stop.
//!
//! The lead and its child are `goal_stub`'s claude stand-in.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{Goal, GoalCheck, GoalLimits, GoalSource, GoalSpec, GoalStatus};
use hyprlayer_core::models::{AgentControlLevel, CutBy, PermissionMode};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, set_level, tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::{StreamRequest, StreamStartOpts};
use tokio::task::JoinSet;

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
    let server = stop_as_a_stop_lands(&mut j, &sandbox, server, &lead, &helper).await;
    let c = server.client();
    tokio::time::sleep(QUIET).await;
    let revived = live(&c, &lead).await;
    resume(&c, &lead).await;
    let idle = arrives(&c, &lead, &reported, 5, IO).await;
    let prompt = hooked(&sandbox, &lead, 8).await.unwrap_or_default();
    settled(&c, &lead).await;
    let told = wakes(&c, &lead).await.len();
    j.guard(
        "the stopped lead stays down, and is given the report once resumed, which keeps the stop",
        !revived && idle && prompt == format!("reminded {notice}") && told == 0,
        json!({ "revived": revived, "reported": idle, "prompt": prompt, "wakes": told }),
    );
    resume(&c, &helper).await;
    goal_stub::control_for(&sandbox, &lead, "slow", "");
    let working = workings(&c, &lead).await;
    say(&mut j, &c, &lead, "E2E_BUSY").await;
    logs(&c, &lead, working + 1, is_working).await;
    let server = stop_as_a_stop_lands(&mut j, &sandbox, server, &lead, &helper).await;
    let c = server.client();
    let busy = arrives(&c, &lead, &reported, 6, IO).await;
    arrives(&c, &lead, WAKE, 1, IO).await;
    let woken = wakes(&c, &lead).await.pop().unwrap_or_default();
    j.guard(
        "the busy lead has it after the restart, and carries on, as nobody stopped it",
        busy && woken.contains(CARRY_ON),
        json!({ "reported": busy, "carryOn": woken.contains(CARRY_ON) }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_messages_are_read_later() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    goal_stub::control(&sandbox, "lifecycle", "");
    let mut j = Journey::new("agent_unread_messages", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &c, &project, "Unread").await,
        "/item/id",
    );
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    update_settings(&mut j, &c, |s| s.agent_control.max_live_children = 10).await;
    let lead = start_lead(&mut j, &c, &ws).await;
    let mut lead_mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN", "").await;

    j.step(
        "a message a stopped child had not read when it is relaunched is read by the new harness",
    );
    let reader = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Reader", "$READER").await;
    for (name, turn) in [("slow", "2"), ("unread", "2"), ("hold", "3")] {
        goal_stub::control_for(&sandbox, &reader, name, turn);
    }
    tell(&mut lead_mcp, &reader, "E2E_READER_BUSY", "queue").await;
    logs(&c, &reader, 1, is_working).await;
    let stopped = lead_mcp
        .call("stop_agent", json!({ "session_id": reader }))
        .await;
    let stopped = !tool_failed(&stopped) && turns_done(&c, &reader, 2).await;
    let sent = tell(&mut lead_mcp, &reader, "E2E_UNREAD", "queue").await;
    let shown = arrives(&c, &reader, "E2E_UNREAD", 1, IO).await;
    let before = heard(&sandbox, &reader, "E2E_UNREAD");
    restart(&c, &reader).await;
    let after = hears(&sandbox, &reader, "E2E_UNREAD", 1).await;
    j.guard(
        "the chat shows it though the stopped harness never read it, and the relaunched one reads it",
        stopped && sent == "sent" && shown && before == 0 && after == 1,
        json!({ "stopped": stopped, "sent": sent, "shown": shown, "readsBefore": before, "readsAfter": after }),
    );
    restart(&c, &reader).await;
    let sent = tell(&mut lead_mcp, &reader, "E2E_NEXT", "queue").await;
    let next = hears(&sandbox, &reader, "E2E_NEXT", 1).await;
    let reads = heard(&sandbox, &reader, "E2E_UNREAD");
    let shown = shows(&c, &reader, "E2E_UNREAD").await;
    j.guard(
        "relaunched again once it had started on the message, the child is not given it twice",
        sent == "sent" && next == 1 && reads == 1 && shown == 1,
        json!({ "sent": sent, "nextReads": next, "reads": reads, "shown": shown }),
    );
    settled(&c, &reader).await;
    stops_reading(&mut j, &c, &sandbox, &reader).await;
    let sent = tell(&mut lead_mcp, &reader, "E2E_CUT_UNREAD", "queue").await;
    let shown = arrives(&c, &reader, "E2E_CUT_UNREAD", 1, IO).await;
    let stopped = lead_mcp
        .call("stop_agent", json!({ "session_id": reader }))
        .await;
    restart(&c, &reader).await;
    tell(&mut lead_mcp, &reader, "E2E_LATER", "queue").await;
    let later = hears(&sandbox, &reader, "E2E_LATER", 1).await;
    let reads = heard(&sandbox, &reader, "E2E_CUT_UNREAD");
    j.guard(
        "a message whose turn a stop cut is not given again",
        sent == "sent" && shown && !tool_failed(&stopped) && later == 1 && reads == 0,
        json!({ "sent": sent, "shown": shown, "laterReads": later, "reads": reads }),
    );

    j.step("a child that exits on its spawner's stop takes the next message");
    let quitter = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Quitter", "$QUITTER").await;
    goal_stub::control_for(&sandbox, &quitter, "slow", "2");
    goal_stub::control_for(&sandbox, &quitter, "exits-on-stop", "1500");
    tell(&mut lead_mcp, &quitter, "E2E_QUITTER_BUSY", "queue").await;
    logs(&c, &quitter, 1, is_working).await;
    let stopped = lead_mcp
        .call("stop_agent", json!({ "session_id": quitter }))
        .await;
    let stopped = !tool_failed(&stopped)
        && eventually(IO, || {
            goal_stub::stdin(&sandbox, &quitter)
                .iter()
                .any(|line| line["request"]["subtype"] == "interrupt")
        })
        .await;
    tokio::time::sleep(EOF_READ).await;
    let sent = tell(&mut lead_mcp, &quitter, "E2E_AFTER_EXIT", "queue").await;
    let reads = hears(&sandbox, &quitter, "E2E_AFTER_EXIT", 1).await;
    j.guard(
        "a message sent while its harness is on the way out resumes it and is read",
        stopped && sent == "sent" && reads == 1,
        json!({ "stopped": stopped, "sent": sent, "reads": reads }),
    );
    settled(&c, &quitter).await;
    let turn = goal_stub::turns(&sandbox, &quitter) + 1;
    goal_stub::control_for(&sandbox, &quitter, "slow", &turn.to_string());
    goal_stub::control_for(&sandbox, &quitter, "exits-on-stop", "0");
    let working = workings(&c, &quitter).await;
    tell(&mut lead_mcp, &quitter, "E2E_QUITTER_AGAIN", "queue").await;
    logs(&c, &quitter, working + 1, is_working).await;
    let sent = tell(&mut lead_mcp, &quitter, "E2E_INSTEAD", "interrupt").await;
    let reads = hears(&sandbox, &quitter, "E2E_INSTEAD", 1).await;
    j.guard(
        "so is a message whose own stop it exits on",
        sent.starts_with("interrupted") && reads == 1,
        json!({ "sent": sent, "reads": reads }),
    );

    j.step("messages that wait for one exit all go to whoever is resumed by the first");
    settled(&c, &quitter).await;
    let turn = goal_stub::turns(&sandbox, &quitter) + 1;
    goal_stub::control_for(&sandbox, &quitter, "slow", &turn.to_string());
    goal_stub::control_for(&sandbox, &quitter, "exits-on-stop", "1500");
    let working = workings(&c, &quitter).await;
    tell(&mut lead_mcp, &quitter, "E2E_QUITTER_LAST", "queue").await;
    logs(&c, &quitter, working + 1, is_working).await;
    let mut senders = Vec::new();
    for _ in 0..4 {
        senders.push(driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN", "").await);
    }
    let stopped = lead_mcp
        .call("stop_agent", json!({ "session_id": quitter }))
        .await;
    tokio::time::sleep(EOF_READ).await;
    let asked = Instant::now();
    let mut waiting: JoinSet<(usize, String)> = (0..)
        .zip(senders)
        .map(|(nth, mut sender)| {
            let quitter = quitter.clone();
            async move {
                tokio::time::sleep(POLLS_APART * nth).await;
                let text = format!("E2E_WAITER_{nth}");
                (
                    nth as usize,
                    tell(&mut sender, &quitter, &text, "queue").await,
                )
            }
        })
        .collect();
    let mut sent = BTreeMap::new();
    while let Some(Ok((nth, outcome))) = waiting.join_next().await {
        sent.insert(nth, outcome);
    }
    let prompt = asked.elapsed() < STALLED;
    let mut reads = Vec::new();
    for nth in 0..4 {
        reads.push(hears(&sandbox, &quitter, &format!("E2E_WAITER_{nth}"), 1).await);
    }
    j.guard(
        "none waits on the harness that took over, and each is read once",
        !tool_failed(&stopped) && prompt && sent.values().all(|s| s == "sent") && reads == [1; 4],
        json!({ "prompt": prompt, "sent": sent, "reads": reads }),
    );

    j.step("a restart leaves a session with a running goal to the goal, whatever waits for it");
    let runner = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Runner", "$RUNNER").await;
    writes_a_lot(&mut j, &c, &sandbox, &runner).await;
    let goal = holds_a_goal(&mut j, &c, &sandbox, &runner, "$RUNNER_GOAL").await;
    let sent = tell(&mut lead_mcp, &runner, "E2E_FOR_THE_RUNNER", "queue").await;
    let launched = goal_stub::launches(&sandbox, &runner).len();
    let spent = env_var(&agent_env(&sandbox, &lead), "HYPRLAYER_AGENT_TOKEN").to_string();
    drop(lead_mcp);
    server.shutdown(&c).await;
    let server = reboot(&mut j, &sandbox).await;
    let c = server.client();
    let reads = hears(&sandbox, &runner, "E2E_FOR_THE_RUNNER", 1).await;
    let relaunch = goal_stub::launches(&sandbox, &runner)
        .into_iter()
        .nth(launched)
        .unwrap_or_default();
    let capped = relaunch.contains("--max-budget-usd");
    let met = goal_over(&c, &goal).await;
    j.guard(
        "the goal relaunches it with its spend cap, it reads the message once, and the goal is met",
        sent == "sent" && capped && reads == 1 && met == GoalStatus::Met,
        json!({ "sent": sent, "capped": capped, "reads": reads, "goal": met }),
    );
    resume(&c, &lead).await;
    let mut lead_mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN_2", &spent).await;
    let ender = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Ender", "$ENDER").await;
    let goal = holds_a_goal(&mut j, &c, &sandbox, &ender, "$ENDER_GOAL").await;
    let sent = tell(&mut lead_mcp, &ender, "E2E_FOR_THE_ENDER", "queue").await;
    let spent = env_var(&agent_env(&sandbox, &lead), "HYPRLAYER_AGENT_TOKEN").to_string();
    drop(lead_mcp);
    j.call(
        &c,
        Request::StopGoal {
            goal_id: goal.clone(),
        },
    )
    .await
    .expect("stop_goal");
    server.shutdown(&c).await;
    let server = reboot(&mut j, &sandbox).await;
    let c = server.client();
    let over = goal_over(&c, &goal).await;
    tokio::time::sleep(QUIET).await;
    let revived = live(&c, &ender).await;
    let reads = heard(&sandbox, &ender, "E2E_FOR_THE_ENDER");
    j.guard(
        "one whose goal was stopped just before the restart stays down",
        sent == "sent" && over == GoalStatus::Stopped && !revived && reads == 0,
        json!({ "sent": sent, "goal": over, "revived": revived, "reads": reads }),
    );
    resume(&c, &ender).await;
    let reads = hears(&sandbox, &ender, "E2E_FOR_THE_ENDER", 1).await;
    j.guard(
        "its message is read once the session is resumed",
        reads == 1,
        json!({ "reads": reads }),
    );
    resume(&c, &lead).await;
    let mut lead_mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN_3", &spent).await;

    j.step("what the server's stop overtakes is read once after the restart: a message to an idle child, and a report to an exited spawner");
    let parked = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Parked", "$PARKED").await;
    let helper = spawn_child(&mut j, &c, &mut lead_mcp, &ws, "Helper", "$HELPER").await;
    let report = format!("Your agent \"Helper\" (session {helper}) finished its turn.");
    let reports = hears(&sandbox, &lead, &report, 1).await;
    stops_reading(&mut j, &c, &sandbox, &parked).await;
    let sent = tell(&mut lead_mcp, &parked, "E2E_OVERTAKEN", "queue").await;
    let shown = arrives(&c, &parked, "E2E_OVERTAKEN", 1, IO).await;
    let before = heard(&sandbox, &parked, "E2E_OVERTAKEN");
    drop(lead_mcp);
    j.call(
        &c,
        Request::ForceStopSession {
            session_id: lead.clone(),
        },
    )
    .await
    .expect("force_stop_session");
    let exited = gone(&c, &lead).await;
    goal_stub::control_for(&sandbox, &lead, "slow-boot", "5000");
    let server = restart_as_a_stop_lands(&mut j, &sandbox, server, &helper, |sandbox| {
        goal_stub::control_for(sandbox, &lead, "slow-boot", "0")
    })
    .await;
    let c = server.client();
    let after = hears(&sandbox, &parked, "E2E_OVERTAKEN", 1).await;
    settled(&c, &parked).await;
    let shows_message = shows(&c, &parked, "E2E_OVERTAKEN").await;
    j.guard(
        "the idle child reads the message it had only been shown",
        sent == "sent" && shown && before == 0 && after == 1 && shows_message == 1,
        json!({ "sent": sent, "readsBefore": before, "reads": after, "shown": shows_message }),
    );
    let after = hears(&sandbox, &lead, &report, reports + 1).await - reports;
    settled(&c, &lead).await;
    let shows_report = shows(&c, &lead, &report).await - reports;
    j.guard(
        "the exited spawner is resumed for the report and reads it",
        exited && after == 1 && shows_report == 1,
        json!({ "exited": exited, "reads": after, "shown": shows_report }),
    );

    j.step("a report the server's stop overtakes is read once by a spawner that was idle");
    stops_reading(&mut j, &c, &sandbox, &lead).await;
    let before = heard(&sandbox, &lead, &report);
    resume(&c, &helper).await;
    let server = restart_as_a_stop_lands(&mut j, &sandbox, server, &helper, |_| {}).await;
    let c = server.client();
    let after = hears(&sandbox, &lead, &report, before + 1).await - before;
    settled(&c, &lead).await;
    let shown = shows(&c, &lead, &report).await - before;
    j.guard(
        "the restart resumes it for the report, which it is given once",
        after == 1 && shown == 1,
        json!({ "reads": after, "shown": shown }),
    );

    j.step(
        "a report the server's stop overtakes leaves a spawner whose turn a person stopped alone",
    );
    settled(&c, &lead).await;
    let before = heard(&sandbox, &lead, &report);
    let turn = goal_stub::turns(&sandbox, &lead) + 1;
    goal_stub::control_for(&sandbox, &lead, "slow", &turn.to_string());
    let working = workings(&c, &lead).await;
    let done = turns(&c, &lead).await;
    say(&mut j, &c, &lead, "E2E_STOP_THIS").await;
    logs(&c, &lead, working + 1, is_working).await;
    c.interrupt_session(lead.clone())
        .await
        .expect("interrupt_session");
    turns_done(&c, &lead, done + 1).await;
    resume(&c, &helper).await;
    let server = restart_as_a_stop_lands(&mut j, &sandbox, server, &helper, |_| {}).await;
    let c = server.client();
    tokio::time::sleep(QUIET).await;
    let revived = live(&c, &lead).await;
    let reads = heard(&sandbox, &lead, &report) - before;
    j.guard(
        "it stays down, as its stopped turn does",
        !revived && reads == 0,
        json!({ "revived": revived, "reads": reads }),
    );
    resume(&c, &lead).await;
    let reads = hears(&sandbox, &lead, &report, before + 1).await - before;
    j.guard(
        "it reads the report once it is resumed",
        reads == 1,
        json!({ "reads": reads }),
    );

    j.step("a report the server's stop overtakes leaves a spawner a person stopped alone");
    settled(&c, &lead).await;
    let before = heard(&sandbox, &lead, &report);
    j.call(
        &c,
        Request::KillSession {
            session_id: lead.clone(),
        },
    )
    .await
    .expect("kill_session");
    let stopped = gone(&c, &lead).await;
    resume(&c, &helper).await;
    let server = restart_as_a_stop_lands(&mut j, &sandbox, server, &helper, |_| {}).await;
    let c = server.client();
    tokio::time::sleep(QUIET).await;
    let revived = live(&c, &lead).await;
    let reads = heard(&sandbox, &lead, &report) - before;
    j.guard(
        "it stays down and is given nothing",
        stopped && !revived && reads == 0,
        json!({ "stopped": stopped, "revived": revived, "reads": reads }),
    );
    resume(&c, &lead).await;
    let reads = hears(&sandbox, &lead, &report, before + 1).await - before;
    j.guard(
        "it reads the report once the person resumes it",
        reads == 1,
        json!({ "reads": reads }),
    );

    j.step("a report that waits for its Lead to exit holds up neither the person nor the server's stop");
    let seat = j
        .call(
            &c,
            Request::MessageLead {
                project_path: project.clone(),
                text: "E2E_SEAT".into(),
            },
        )
        .await
        .expect("message_lead");
    let seat = seat.as_str().unwrap_or_default().to_string();
    j.alias(&seat, "$SEAT");
    turns_done(&c, &seat, 1).await;
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN", "").await;
    let scout = spawn_child(&mut j, &c, &mut seat_mcp, &ws, "Scout", "$SCOUT").await;
    drop(seat_mcp);
    let report = format!("Your agent \"Scout\" (session {scout}) finished its turn.");
    let before = hears(&sandbox, &seat, &report, 1).await;
    settled(&c, &seat).await;
    report_to_a_leaving_lead(&mut j, &c, &sandbox, &seat, &[&scout], LEAVES).await;
    let asked = Instant::now();
    let ran = j
        .call(
            &c,
            Request::RestartLead {
                project_path: project.clone(),
            },
        )
        .await
        .expect("restart_lead");
    let prompt = asked.elapsed() < HELD_UP;
    let reads = hears(&sandbox, &seat, &report, before + 1).await - before;
    j.guard(
        "the person's Restart goes ahead at once, and the relaunched Lead reads the report once",
        prompt && ran == json!(true) && reads == 1,
        json!({ "prompt": prompt, "ran": ran, "reads": reads }),
    );
    settled(&c, &seat).await;
    let before = heard(&sandbox, &seat, &report);
    report_to_a_leaving_lead(&mut j, &c, &sandbox, &seat, &[&scout], LEAVES).await;
    server.shutdown(&c).await;
    let server = reboot(&mut j, &sandbox).await;
    let c = server.client();
    let reads = hears(&sandbox, &seat, &report, before + 1).await - before;
    settled(&c, &seat).await;
    let shown = shows(&c, &seat, &report).await - before;
    j.guard(
        "a server stopped during the wait keeps the report, and the next one gives it once",
        reads == 1 && shown == 1,
        json!({ "reads": reads, "shown": shown }),
    );

    j.step("a Lead whose harness hangs on its way out holds up neither child's report");
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN_2", "").await;
    let ranger = spawn_child(&mut j, &c, &mut seat_mcp, &ws, "Ranger", "$RANGER").await;
    drop(seat_mcp);
    let reports = [
        report,
        format!("Your agent \"Ranger\" (session {ranger}) finished its turn."),
    ];
    hears(&sandbox, &seat, &reports[1], 1).await;
    settled(&c, &seat).await;
    resume(&c, &scout).await;
    let before = reports.each_ref().map(|r| heard(&sandbox, &seat, r));
    report_to_a_leaving_lead(&mut j, &c, &sandbox, &seat, &[&scout, &ranger], HANGS).await;
    let reported = Instant::now();
    eventually(BOTH_KEPT, || held(&sandbox, &seat) == 2).await;
    let kept = held(&sandbox, &seat);
    eprintln!("[e2e] {kept} reports kept after {:?}", reported.elapsed());
    let crashed = server.crash().await;
    let server = reboot(&mut j, &sandbox).await;
    let c = server.client();
    let mut reads = [0; 2];
    for (i, report) in reports.iter().enumerate() {
        reads[i] = hears(&sandbox, &seat, report, before[i] + 1).await - before[i];
    }
    settled(&c, &seat).await;
    let mut shown = [0; 2];
    for (i, report) in reports.iter().enumerate() {
        shown[i] = shows(&c, &seat, report).await - before[i];
    }
    j.guard(
        "both reports are kept while it hangs, and the server's crash loses neither: the relaunched Lead reads each once",
        kept == 2 && crashed && reads == [1, 1] && shown == [1, 1],
        json!({ "kept": kept, "crashed": crashed, "reads": reads, "shown": shown }),
    );
    j.finish();
}

const POLLS_APART: Duration = Duration::from_millis(12);
const STALLED: Duration = Duration::from_secs(8);
const HELD_UP: Duration = Duration::from_secs(3);

const LEAVES: Duration = Duration::from_secs(6);
const HANGS: Duration = Duration::from_secs(120);
const BOTH_KEPT: Duration = Duration::from_secs(18);

async fn report_to_a_leaving_lead(
    j: &mut Journey,
    c: &RpcClient,
    sandbox: &Sandbox,
    lead: &str,
    children: &[&str],
    lingers: Duration,
) {
    for child in children {
        let turn = goal_stub::turns(sandbox, child) + 1;
        goal_stub::control_for(sandbox, child, "slow", &turn.to_string());
        let working = workings(c, child).await;
        say(j, c, child, "E2E_REPORTS_LATER").await;
        logs(c, child, working + 1, is_working).await;
    }
    let turn = goal_stub::turns(sandbox, lead) + 1;
    let leaves = format!("{turn} {}", lingers.as_millis());
    goal_stub::control_for(sandbox, lead, "leaves", &leaves);
    let done = turns(c, lead).await;
    say(j, c, lead, "E2E_LEAVES").await;
    turns_done(c, lead, done + 1).await;
    tokio::time::sleep(EOF_READ).await;
    for child in children {
        let done = turns(c, child).await;
        c.interrupt_session(child.to_string())
            .await
            .expect("interrupt_session");
        turns_done(c, child, done + 1).await;
    }
    tokio::time::sleep(EOF_READ).await;
}

fn held(sandbox: &Sandbox, id: &str) -> i64 {
    rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db"))
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM held_messages WHERE session_id = ?1",
                [id],
                |row| row.get(0),
            )
        })
        .unwrap_or(0)
}

async fn writes_a_lot(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, id: &str) {
    let line = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "long ".repeat(50_000) }] },
        "session_id": id,
    });
    goal_stub::control_for(sandbox, id, "script", &format!("{line}\n").repeat(40));
    let done = turns(c, id).await;
    say(j, c, id, "E2E_WRITE_A_LOT").await;
    turns_done(c, id, done + 1).await;
    goal_stub::control_for(sandbox, id, "script", "");
}

async fn holds_a_goal(
    j: &mut Journey,
    c: &RpcClient,
    sandbox: &Sandbox,
    session: &str,
    alias: &str,
) -> String {
    let turn = goal_stub::turns(sandbox, session) + 1;
    goal_stub::control_for(sandbox, session, "hold", &turn.to_string());
    let goal = start_goal(j, c, session, alias).await;
    eventually(IO, || goal_stub::turns(sandbox, session) == turn).await;
    goal
}

async fn start_goal(j: &mut Journey, c: &RpcClient, session: &str, alias: &str) -> String {
    let started = j
        .call(
            c,
            Request::StartGoal {
                request: StartGoalRequest {
                    target: GoalTarget::Session {
                        session_id: session.into(),
                    },
                    spec: GoalSpec {
                        condition: "The check passes.".into(),
                        work_prompt: "Work toward the goal.".into(),
                        source: GoalSource::Composer,
                        source_ref: None,
                        source_phase: None,
                        checks: vec![GoalCheck::Command {
                            command: "exit 0".into(),
                            timeout_secs: 60,
                            label: None,
                            cwd: None,
                            phases: vec![],
                        }],
                        limits: GoalLimits {
                            max_iterations: 10,
                            max_cost_usd: Some(10.0),
                            max_tokens: None,
                            max_active_secs: 3600,
                        },
                    },
                },
            },
        )
        .await
        .expect("start_goal");
    let goal: Goal = serde_json::from_value(started).expect("start_goal answers a goal");
    j.alias(&goal.id, alias);
    goal.id
}

async fn goal_over(c: &RpcClient, goal: &str) -> GoalStatus {
    let deadline = Instant::now() + IO;
    loop {
        let status = c
            .get_goal(goal.to_string())
            .await
            .expect("get_goal")
            .goal
            .status;
        if status != GoalStatus::Running || Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn reboot(j: &mut Journey, sandbox: &Sandbox) -> Server {
    let server = Server::start(sandbox).await;
    j.call(
        &server.client(),
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    server
}

const EOF_READ: Duration = Duration::from_millis(300);

async fn spawn_child(
    j: &mut Journey,
    c: &RpcClient,
    spawner: &mut McpDriver,
    ws: &str,
    title: &str,
    alias: &str,
) -> String {
    let spawned = spawner
        .call(
            "spawn_agent",
            json!({ "prompt": "E2E_CHILD", "title": title, "harness": "claude", "workstream_id": ws }),
        )
        .await;
    let child = text(&parsed(&spawned), "/sessionId");
    j.alias(&child, alias);
    turns_done(c, &child, 1).await;
    child
}

async fn tell(sender: &mut McpDriver, to: &str, text: &str, delivery: &str) -> String {
    let sent = sender
        .call(
            "message_agent",
            json!({ "session_id": to, "text": text, "delivery": delivery }),
        )
        .await;
    tool_text(&sent).trim_matches('"').to_string()
}

async fn stops_reading(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, id: &str) {
    let done = turns(c, id).await;
    let turn = goal_stub::turns(sandbox, id) + 1;
    goal_stub::control_for(sandbox, id, "unread", &turn.to_string());
    say(j, c, id, "E2E_LAST_READ").await;
    turns_done(c, id, done + 1).await;
}

async fn restart_as_a_stop_lands(
    j: &mut Journey,
    sandbox: &Sandbox,
    server: Server,
    child: &str,
    while_down: impl FnOnce(&Sandbox),
) -> Server {
    let c = server.client();
    goal_stub::control_for(sandbox, child, "slow", "");
    goal_stub::control_for(sandbox, child, "slow-stop", "500");
    let working = workings(&c, child).await;
    say(j, &c, child, "E2E_SLOW_STOP").await;
    logs(&c, child, working + 1, is_working).await;
    c.interrupt_session(child.to_string())
        .await
        .expect("interrupt_session");
    server.shutdown(&c).await;
    goal_stub::control_for(sandbox, child, "slow", "0");
    while_down(sandbox);
    reboot(j, sandbox).await
}

async fn restart(c: &RpcClient, id: &str) {
    c.restart_session_stream(id.to_string(), None, None, None)
        .await
        .expect("restart_session");
}

fn heard(sandbox: &Sandbox, id: &str, needle: &str) -> usize {
    goal_stub::stdin(sandbox, id)
        .iter()
        .filter_map(|line| line["message"]["content"].as_str())
        .filter(|text| text.contains(needle))
        .count()
}

async fn hears(sandbox: &Sandbox, id: &str, needle: &str, count: usize) -> usize {
    eventually(IO, || heard(sandbox, id, needle) >= count).await;
    heard(sandbox, id, needle)
}

async fn shows(c: &RpcClient, id: &str, needle: &str) -> usize {
    log(c, id)
        .await
        .iter()
        .filter(|e| matches!(e, SessionEvent::UserMessage { text, .. } if text.contains(needle)))
        .count()
}

const WAKE: &str = "hyprlayer restarted at";
const CARRY_ON: &str = "carry on";

async fn stop_as_a_stop_lands(
    j: &mut Journey,
    sandbox: &Sandbox,
    server: Server,
    lead: &str,
    helper: &str,
) -> Server {
    goal_stub::control_for(sandbox, lead, "slow", "");
    restart_as_a_stop_lands(j, sandbox, server, helper, |sandbox| {
        goal_stub::control_for(sandbox, lead, "slow", "0")
    })
    .await
}

async fn wakes(c: &RpcClient, id: &str) -> Vec<String> {
    log(c, id)
        .await
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::UserMessage { text, .. } if text.contains(WAKE) => Some(text),
            _ => None,
        })
        .collect()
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
