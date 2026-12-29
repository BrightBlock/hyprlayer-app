//! A spawner hears its children without polling: a child's permission ask, its question and its
//! turn-end report arrive in the spawner's conversation, naming the child, even after the agent-hop
//! limit has refused everything else. A turn that only waits on its own background work, or one a
//! wait already returned, sends nothing.
//!
//! The lead and its composer child are `goal_stub`'s claude stand-in; the PTY child is
//! `agent_stub`'s PTY claude.

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode, PtyAgentState};
use hyprlayer_core::settings::GuardrailRule;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, agent_env, env_var, install, launch_log, lines, set_engine, set_level,
    tool_failed, tool_text, type_line, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control_for};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, keystrokes, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

/// Above the four messages the lead sends its child, which count on the child.
const HOPS: u32 = 6;
const IO: Duration = Duration::from_secs(30);
/// How long a notice that must not come is given to show up anyway.
const QUIET: Duration = Duration::from_secs(4);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_child_notices() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("agent_child_notices", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Notices").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    update_settings(&mut j, &c, |s| {
        s.multiplexer.enabled = true;
        s.multiplexer.actions_in_cli = false;
        s.agent_control.max_live_children = 10;
        s.agent_control.max_agent_hops = HOPS;
    })
    .await;
    let lead = start_session(&mut j, &c, &ws, "Lead", "$LEAD").await;
    let mut mcp = driver(&mut j, &sandbox, &lead, "$LEAD_TOKEN").await;

    j.step("the lead's agent hops are spent, so one more wake is refused");
    let mut spent = Vec::new();
    for _ in 0..HOPS {
        spent.push(wake_id(
            &mcp.call(
                "wake_when",
                json!({ "condition": { "kind": "after", "secs": 1 } }),
            )
            .await,
        ));
    }
    let mut woke = true;
    for id in &spent {
        woke &= turns_with(&c, &lead, &format!("wake {id}]"), 1).await;
    }
    let refused = refused_wake(&c, &mut mcp, &lead).await;
    j.guard(
        "every wake up to the hop limit lands and the next is dropped",
        woke && refused,
        json!({ "landed": woke, "nextRefused": refused }),
    );

    j.step("a composer child's first turn end reaches the lead with its report");
    let spawned = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_CHILD", "title": "Child", "harness": "claude" }),
        )
        .await,
    );
    let child = text(&spawned, "/sessionId");
    j.alias(&child, "$CHILD");
    let ended =
        format!("Your agent \"Child\" (session {child}) finished its turn. Its report:\n\n");
    let reported = turns_with(&c, &lead, &ended, 1).await;
    let reply = last_reply(&c, &child).await;
    let carries = notices(&c, &lead, &ended)
        .await
        .first()
        .is_some_and(|n| reply.as_deref().is_some_and(|r| n.ends_with(r)));
    j.guard(
        "one [from hyprlayer] message names the child and carries its last reply, past the spent hop limit",
        reported && carries,
        json!({ "reported": reported, "carriesTheReply": carries }),
    );

    j.step("the child's question reaches the lead with its options");
    control_for(&sandbox, &child, "ask-question", "2");
    message(&mut mcp, &child, "E2E_TURN_2").await;
    let question = format!(
        "Your agent \"Child\" (session {child}) asks a question:\n- Ship it? Options: Yes (ship now), No (hold)\n\nAnswer with answer_question (request_id q-2)"
    );
    let heard = turns_with(&c, &lead, &question, 1).await;
    let answered = mcp
        .call(
            "answer_question",
            json!({ "session_id": child, "request_id": "q-2", "answers": { "Ship it?": "Yes" } }),
        )
        .await;
    let then_ended = turns_with(&c, &lead, &ended, 2).await;
    j.guard(
        "the question and its options arrive, and the turn's end after the lead answers",
        heard && !tool_failed(&answered) && then_ended,
        json!({ "question": heard, "answered": tool_text(&answered), "turnEnd": then_ended }),
    );

    j.step("a turn a wait already returned sends nothing");
    // Held until the wait is under way, so the wait spans the turn's end.
    control_for(&sandbox, &child, "hold", "3");
    message(&mut mcp, &child, "E2E_TURN_3").await;
    let held =
        eventually_async(|| async { !notices(&c, &child, "E2E_TURN_3").await.is_empty() }).await;
    let release = sandbox.root.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        std::fs::write(release.join("goal-control").join("release"), "").expect("release the turn");
    });
    let waited = parsed(
        &mcp.call(
            "wait_agent",
            json!({ "session_id": child, "until": "idle", "timeout_sec": 30 }),
        )
        .await,
    );
    let quiet = !arrives(&c, &lead, &ended, 3, QUIET).await;
    j.guard(
        "wait_agent returns the held turn's end, and no turn-end notice repeats it",
        held && waited["state"] == json!("idle") && quiet,
        json!({ "held": held, "state": waited["state"], "noNotice": quiet }),
    );

    j.step("the child's permission ask reaches the lead, and its turn left waiting on a subagent sends no end");
    control_for(&sandbox, &child, "ask", "4");
    control_for(&sandbox, &child, "task-lands", "4");
    message(&mut mcp, &child, "E2E_TURN_4").await;
    let asked = format!(
        "Your agent \"Child\" (session {child}) asks permission to run Bash:\n\n```bash\necho hi\n```\n\nAnswer with answer_prompt (request_id perm-4)"
    );
    let heard = turns_with(&c, &lead, &asked, 1).await;
    j.call(
        &c,
        Request::RespondPermission {
            session_id: child.clone(),
            request_id: "perm-4".into(),
            allow: true,
            message: None,
        },
    )
    .await
    .expect("respond_permission");
    let done = turns_done(&c, &child, 4).await;
    let quiet = !arrives(&c, &lead, &ended, 3, QUIET).await;
    j.guard(
        "the ask arrives once with its tool, command and request id; the turn ends with its Task open, and no turn-end notice follows",
        heard && done && quiet && notices(&c, &lead, &asked).await.len() == 1,
        json!({ "ask": heard, "turnDone": done, "noTurnEnd": quiet }),
    );

    j.step("the turn the child's subagent starts by landing, which no message opened, reaches the lead");
    let idle = !in_turn(&c, &child).await;
    goal_stub::control(&sandbox, "release", "");
    let landed = turns_done(&c, &child, 5).await;
    let reported = turns_with(&c, &lead, &ended, 3).await;
    let carries = notices(&c, &lead, &ended)
        .await
        .last()
        .is_some_and(|n| n.ends_with("the subagent is back"));
    let settled = !in_turn(&c, &child).await;
    j.guard(
        "the subagent's own rows open no turn, and the turn its end starts is reported once with its reply",
        idle && landed && reported && carries && settled,
        json!({
            "idleWhileItRuns": idle,
            "turnDone": landed,
            "reported": reported,
            "carriesTheReply": carries,
            "idleAfter": settled,
        }),
    );

    j.step("a child cut by a send now reports once, when the message is answered");
    goal_stub::clear(&sandbox, "release");
    goal_stub::control(&sandbox, "cut-in", "1");
    goal_stub::control(&sandbox, "hold", "2");
    let spawned = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_CUT", "title": "Cut", "harness": "claude" }),
        )
        .await,
    );
    let cut = text(&spawned, "/sessionId");
    j.alias(&cut, "$CUT");
    let partial =
        eventually_async(|| async { last_reply(&c, &cut).await.as_deref() == Some("working") })
            .await;
    c.send_message_now(
        cut.clone(),
        "E2E_NOW".into(),
        vec![],
        None,
        Some("cut-now".into()),
        None,
    )
    .await
    .expect("send_message_now");
    let taken = eventually_async(|| async { !notices(&c, &cut, "E2E_NOW").await.is_empty() }).await;
    let ended = format!("Your agent \"Cut\" (session {cut}) finished its turn.");
    let quiet = !arrives(&c, &lead, &ended, 1, QUIET).await;
    goal_stub::control(&sandbox, "release", "");
    let told = told_once(&c, &lead, &ended).await;
    let reply = last_reply(&c, &cut).await;
    let carries = notices(&c, &lead, &ended)
        .await
        .first()
        .is_some_and(|n| reply.as_deref().is_some_and(|r| n.ends_with(r)));
    goal_stub::clear(&sandbox, "cut-in");
    goal_stub::clear(&sandbox, "hold");
    j.guard(
        "no notice carries the cut turn's partial reply, and the answer's end sends the only one",
        partial && taken && quiet && told && carries,
        json!({
            "partialReply": partial,
            "messageTaken": taken,
            "noNoticeWhileItWorks": quiet,
            "toldOnce": told,
            "carriesTheReply": carries,
        }),
    );

    j.step("a PTY child's permission prompt reaches the lead as its screen draws it");
    let pty = text(
        &parsed(
            &mcp.call(
                "spawn_agent",
                json!({ "prompt": "E2E_PTY", "title": "Pty", "terminal_engine": "claude-code" }),
            )
            .await,
        ),
        "/terminalId",
    );
    j.alias(&pty, "$PTY");
    let stdin = launch_log(&sandbox, &pty).join("stdin.log");
    // The paste's last line logs only once its Enter lands.
    eventually(IO, || {
        lines(&stdin).iter().any(|l| l.ends_with("\x1b[201~"))
    })
    .await;
    reaches(&c, &ws, &pty, PtyAgentState::Idle).await;
    type_line(&c, &pty, "ask").await;
    let pty_asked = format!("Your agent \"Pty\" (terminal {pty}) is asking:");
    let heard = turns_with(&c, &lead, &pty_asked, 1).await;
    let shown = notices(&c, &lead, &pty_asked)
        .await
        .first()
        .is_some_and(|n| {
            n.contains("rm -rf build")
                && n.contains("Options: 1. Yes · 2. No")
                && n.contains("prompt_id ")
        });
    j.guard(
        "the notice carries the prompt's text, numbered options and prompt id",
        heard && shown,
        json!({ "ask": heard, "showsThePrompt": shown }),
    );

    j.step("a PTY child's Stop reaches the lead with its last message");
    c.terminal_write(pty.clone(), keystrokes("\r"))
        .await
        .expect("terminal_write");
    reaches(&c, &ws, &pty, PtyAgentState::Idle).await;
    type_line(&c, &pty, "work").await;
    let pty_ended =
        format!("Your agent \"Pty\" (terminal {pty}) finished its turn. Its report:\n\ndone: work");
    let reported = turns_with(&c, &lead, &pty_ended, 1).await;
    j.guard(
        "the turn's report arrives as the Stop hook's last assistant message",
        reported,
        json!({ "reported": reported }),
    );

    j.step("the hop limit still holds for everything else");
    let refused = refused_wake(&c, &mut mcp, &lead).await;
    j.guard(
        "notices never reset or spend the limit: a later wake is still refused",
        refused,
        json!({ "refused": refused }),
    );

    j.step("a turn end whose send fails, as the Lead can't relaunch for its new rules, waits for its next launch");
    let seat = message_lead(&mut j, &c, &project, "E2E_LEAD").await;
    j.alias(&seat, "$SEAT");
    turns_done(&c, &seat, 1).await;
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN").await;
    let spawned = parsed(
        &seat_mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_KEPT", "title": "Kept", "harness": "claude", "workstream_id": ws }),
            )
            .await,
    );
    let kept = text(&spawned, "/sessionId");
    j.alias(&kept, "$KEPT");
    let ended = format!("Your agent \"Kept\" (session {kept}) finished its turn.");
    let first = turns_with(&c, &seat, &ended, 1).await && turns_done(&c, &seat, 2).await;
    control_for(&sandbox, &kept, "hold", "2");
    message(&mut seat_mcp, &kept, "E2E_TURN_2").await;
    let held =
        eventually_async(|| async { !notices(&c, &kept, "E2E_TURN_2").await.is_empty() }).await;
    block_relaunch(&mut j, &c, &sandbox, "e2e-turn-end").await;
    goal_stub::control(&sandbox, "release", "");
    let refused = eventually(IO, || logged(&sandbox, &[&seat, "failed to start"]) == 1).await;
    set_claude_version(&mut j, &c, &sandbox, None).await;
    let unsent = notices(&c, &seat, &ended).await.len() == 1;
    let same = message_lead(&mut j, &c, &project, "E2E_BACK").await == seat;
    let told = turns_with(&c, &seat, &ended, 2).await;
    let once = !arrives(&c, &seat, &ended, 3, QUIET).await;
    j.guard(
        "the Lead that takes the next message reads the turn end it missed, once",
        first && held && refused && unsent && same && told && once,
        json!({
            "firstTurnEnd": first,
            "held": held,
            "relaunchFailed": refused,
            "unsent": unsent,
            "sameLead": same,
            "told": told,
            "once": once,
        }),
    );

    j.step("a wake whose send fails the same way, and one that comes due while that Lead is down, wait for its next launch");
    let other = start_session(&mut j, &c, &ws, "Other", "$OTHER").await;
    eventually_async(|| async { !in_turn(&c, &seat).await }).await;
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN_2").await;
    control_for(&sandbox, &other, "hold", "2");
    send(&c, &other, "E2E_HELD").await;
    let held = eventually_async(|| async { in_turn(&c, &other).await }).await;
    let mut wakes = Vec::new();
    for until in ["idle", "exited"] {
        let condition = json!({ "kind": "session", "sessionId": other, "until": until });
        let set = seat_mcp
            .call("wake_when", json!({ "condition": condition }))
            .await;
        assert!(!tool_failed(&set), "wake_when: {}", tool_text(&set));
        wakes.push(format!("wake {}", wake_id(&set)));
    }
    block_relaunch(&mut j, &c, &sandbox, "e2e-wake").await;
    goal_stub::control(&sandbox, "release", "");
    let refused = eventually(IO, || logged(&sandbox, &[&seat, "failed to start"]) == 2).await;
    j.call(
        &c,
        Request::KillSession {
            session_id: other.clone(),
        },
    )
    .await
    .expect("kill_session");
    let down = eventually(IO, || {
        logged(&sandbox, &[&wakes[1], "not delivered to session"]) == 1
    })
    .await;
    set_claude_version(&mut j, &c, &sandbox, None).await;
    let same = message_lead(&mut j, &c, &project, "E2E_WAKES").await == seat;
    let failed_send = told_once(&c, &seat, &wakes[0]).await;
    let while_down = told_once(&c, &seat, &wakes[1]).await;
    j.guard(
        "the Lead that takes the next message reads both wakes, once each",
        held && refused && down && same && failed_send && while_down,
        json!({
            "held": held,
            "relaunchFailed": refused,
            "secondCameDueWhileDown": down,
            "sameLead": same,
            "failedSendTold": failed_send,
            "dueWhileDownTold": while_down,
        }),
    );

    j.step("a report that the Lead's message was not delivered, whose send fails the same way, waits for its next launch");
    let holder = start_session(&mut j, &c, &ws, "Holder", "$HOLDER").await;
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN_3").await;
    control_for(&sandbox, &holder, "queue-crash", "2");
    send(&c, &holder, "E2E_BUSY").await;
    let busy = eventually_async(|| async { runs_tool(&c, &holder, "toolu-long").await }).await;
    block_relaunch(&mut j, &c, &sandbox, "e2e-report").await;
    message(&mut seat_mcp, &holder, "E2E_UNREAD").await;
    let refused = eventually(IO, || logged(&sandbox, &[&seat, "failed to start"]) == 3).await;
    set_claude_version(&mut j, &c, &sandbox, None).await;
    let same = message_lead(&mut j, &c, &project, "E2E_REPORT").await == seat;
    let told = told_once(
        &c,
        &seat,
        &format!("Your message to session {holder} was not delivered"),
    )
    .await;
    j.guard(
        "the Lead that takes the next message reads the report, once",
        busy && refused && same && told,
        json!({
            "holderBusy": busy,
            "relaunchFailed": refused,
            "sameLead": same,
            "told": told,
        }),
    );

    j.step(
        "ending the Lead yourself emits no relaunch-failed notice when its children finish turns",
    );
    let mut rx = c.take_events().expect("take_events");
    let ended_child = start_session(&mut j, &c, &ws, "EndedChild", "$ENDED_CHILD").await;
    let mut seat_mcp = driver(&mut j, &sandbox, &seat, "$SEAT_TOKEN_4").await;
    let spawned = parsed(
        &seat_mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_KID", "title": "QuietKid", "harness": "claude", "workstream_id": ws }),
            )
            .await,
    );
    let quiet_kid = text(&spawned, "/sessionId");
    turns_done(&c, &quiet_kid, 1).await;
    eventually_async(|| async { !in_turn(&c, &seat).await }).await;
    j.call(
        &c,
        Request::KillSession {
            session_id: seat.clone(),
        },
    )
    .await
    .expect("kill_session");
    let _ = hyprlayer_e2e::events_until(&mut rx, Duration::from_millis(500), |_| false).await;
    send(&c, &quiet_kid, "E2E_AFTER_LEAD_ENDED").await;
    turns_done(&c, &quiet_kid, 2).await;
    let spurious: Vec<String> = hyprlayer_e2e::events_until(&mut rx, QUIET, |_| false)
        .await
        .into_iter()
        .filter_map(|e| match e {
            hyprlayer_core::models::RuntimeEvent::UiRequested {
                request: hyprlayer_core::models::UiRequest::Notify { title, .. },
            } => Some(title),
            _ => None,
        })
        .collect();
    let _ = ended_child;
    j.guard(
        "no Lead couldn't relaunch notice is emitted after the user ends the Lead",
        spurious.is_empty(),
        json!({ "spuriousNotifies": spurious }),
    );
    j.finish();
}

async fn block_relaunch(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, rule: &str) {
    update_settings(j, c, |s| {
        let mut lead = s.agent_control.lead();
        lead.rules.push(GuardrailRule {
            id: rule.into(),
            title: "E2E".into(),
            text: "A rule the running Lead has not read.".into(),
            enabled: true,
        });
        s.agent_control.lead = Some(lead);
    })
    .await;
    set_claude_version(j, c, sandbox, Some("2.1.280 (Claude Code)\n")).await;
}

fn logged(sandbox: &Sandbox, all: &[&str]) -> usize {
    sandbox
        .server_log()
        .lines()
        .filter(|line| all.iter().all(|part| line.contains(part)))
        .count()
}

async fn told_once(c: &RpcClient, lead: &str, needle: &str) -> bool {
    turns_with(c, lead, needle, 1).await && !arrives(c, lead, needle, 2, QUIET).await
}

async fn send(c: &RpcClient, session_id: &str, text: &str) {
    c.send_user_message(session_id.into(), text.into(), vec![], None, None, None)
        .await
        .expect("send_user_message");
}

async fn runs_tool(c: &RpcClient, session_id: &str, tool: &str) -> bool {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::ToolUse { id, .. } if id == tool))
}

async fn message_lead(j: &mut Journey, c: &RpcClient, project: &str, text: &str) -> String {
    let lead = j
        .call(
            c,
            Request::MessageLead {
                project_path: project.to_string(),
                text: text.into(),
            },
        )
        .await
        .expect("message_lead");
    lead.as_str().unwrap_or_default().to_string()
}

async fn set_claude_version(
    j: &mut Journey,
    c: &RpcClient,
    sandbox: &Sandbox,
    version: Option<&str>,
) {
    match version {
        Some(version) => goal_stub::control(sandbox, "version", version),
        None => goal_stub::clear(sandbox, "version"),
    }
    j.call(c, Request::RedetectBinaries {})
        .await
        .expect("redetect_binaries");
}

/// A one-second wake for the lead, `true` when it never lands.
async fn refused_wake(c: &RpcClient, mcp: &mut McpDriver, lead: &str) -> bool {
    let id = wake_id(
        &mcp.call(
            "wake_when",
            json!({ "condition": { "kind": "after", "secs": 1 } }),
        )
        .await,
    );
    !arrives(c, lead, &format!("wake {id}]"), 1, QUIET).await
}

/// Whether the lead has `count` user turns containing `needle` within `wait`.
async fn arrives(c: &RpcClient, lead: &str, needle: &str, count: usize, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        if notices(c, lead, needle).await.len() >= count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn turns_with(c: &RpcClient, lead: &str, needle: &str, count: usize) -> bool {
    arrives(c, lead, needle, count, IO).await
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

/// A session's user turns containing `needle`, oldest first.
async fn notices(c: &RpcClient, lead: &str, needle: &str) -> Vec<String> {
    c.get_session_log(lead.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::UserMessage { text, .. } if text.contains(needle) => Some(text),
            _ => None,
        })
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

async fn in_turn(c: &RpcClient, session_id: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == session_id && a.session.working)
}

async fn message(mcp: &mut McpDriver, session_id: &str, text: &str) {
    let sent = mcp
        .call(
            "message_agent",
            json!({ "session_id": session_id, "text": text }),
        )
        .await;
    assert!(!tool_failed(&sent), "message_agent: {}", tool_text(&sent));
}

async fn start_session(
    j: &mut Journey,
    c: &RpcClient,
    ws: &str,
    title: &str,
    alias: &str,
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
    j.alias(&session.id, alias);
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
    turns_done(c, &session.id, 1).await;
    session.id
}

async fn driver(j: &mut Journey, sandbox: &Sandbox, session_id: &str, token: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let env = agent_env(sandbox, session_id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), token);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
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

async fn reaches(c: &RpcClient, ws: &str, terminal: &str, want: PtyAgentState) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let state = c
            .list_pty_agents(Some(ws.to_string()))
            .await
            .expect("list_pty_agents")
            .into_iter()
            .find(|a| a.terminal_id == terminal)
            .map(|a| a.state);
        if state == Some(want) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn wake_id(result: &Value) -> String {
    text(&parsed(result), "/wake/id")
}

fn parsed(result: &Value) -> Value {
    if tool_failed(result) {
        return json!({ "error": tool_text(result) });
    }
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}
