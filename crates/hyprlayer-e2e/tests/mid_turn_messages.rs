//! A message sent while a turn runs joins that turn at the harness's next step,
//! as claude's own CLI does: it interrupts nothing, its echo lands where the
//! model read it, and one still waiting can be withdrawn.
//!
//! The harness is a stub speaking claude's queue protocol (`uuid` in, then
//! `command_lifecycle` queued/started/completed out), not the real binary;
//! `claude_driver_smoke` covers that against the real one.

use std::time::Duration;

use hyprlayer_core::models::{CutBy, LogCursor};
use hyprlayer_core::{Harness, PermissionMode, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::mid_turn::{
    Heard, background_pending, cut_or_join, enter, hear, hear_stop, is_writing, wait_for,
};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, claude_stubs, codex_lead_stub, json, text,
};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(800);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_turn_messages() {
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", claude_stubs::MID_TURN);
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let harness_log = sandbox.root.join("harness.log");
    let harness_saw = |needle: &str| {
        std::fs::read_to_string(&harness_log)
            .unwrap_or_default()
            .contains(needle)
    };
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("mid_turn_messages", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Mid-turn messages").await;
    let ws = text(&view, "/item/id");

    j.step("an idle send opens its turn at once");
    let (session, _prompt, _stream_id, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_HELLO".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                // A start without one gets a minted id, which would make the report differ per run.
                client_message_id: Some("first-turn".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$SESSION");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let hello = recv_until(&mut events, is_turn_done).await;
    j.guard(
        "the first message echoes and its turn completes",
        echo_index(&hello, Some("first-turn")).is_some() && hello.iter().any(is_turn_done),
        json!({ "events": shape(&hello) }),
    );
    j.guard(
        "the harness's lifecycle frames for the app's own messages never reach the client",
        !hello.iter().any(is_lifecycle),
        json!({ "events": shape(&hello) }),
    );

    j.step("a message sent mid-turn joins the running turn");
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_STEER run the slow tool",
        "steer-turn",
    )
    .await;
    let running = recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    j.guard(
        "the turn's tool is running when the next message is sent",
        running
            .iter()
            .any(|e| matches!(e, SessionEvent::ToolUse { .. })),
        json!({ "events": shape(&running) }),
    );
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_MIDTURN also mention lemons",
        "mid-turn",
    )
    .await;
    let turn = recv_until(&mut events, is_turn_done).await;
    let after = quiet(&mut events).await;
    let mid = echo_index(&turn, Some("mid-turn"));
    let result = turn
        .iter()
        .position(|e| matches!(e, SessionEvent::ToolResult { .. }));
    j.guard(
        "its echo waits for the running tool's result, where the harness took it in",
        matches!((result, mid), (Some(r), Some(m)) if r < m),
        json!({ "events": shape(&turn) }),
    );
    j.guard(
        "the reply that follows heard it",
        turn.iter().any(
            |e| matches!(e, SessionEvent::AssistantText { text, .. } if text == "E2E_HEARD_STEER"),
        ),
        json!({ "events": shape(&turn) }),
    );
    j.guard(
        "it joins the running turn instead of opening its own",
        turn.iter().filter(|e| is_turn_done(e)).count() == 1 && after.is_empty(),
        json!({ "turn": shape(&turn), "after": shape(&after) }),
    );
    j.guard(
        "the running tool was not interrupted",
        turn.iter().any(|e| {
            matches!(
                e,
                SessionEvent::ToolResult {
                    is_error: false,
                    ..
                }
            )
        }),
        json!({ "events": shape(&turn) }),
    );
    j.guard(
        "the harness received it while the tool ran",
        harness_saw("E2E_MIDTURN"),
        json!({ "harness_saw": harness_saw("E2E_MIDTURN") }),
    );

    j.step("the stored transcript keeps the harness's order");
    let log = j
        .call(
            &client,
            Request::GetSessionLog {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("get_session_log");
    let order = stored_order(&log);
    j.guard(
        "tool result, then the mid-turn message, then the reply",
        order.windows(3).any(|w| {
            w == [
                "toolResult",
                "userMessage:mid-turn",
                "assistantText:E2E_HEARD_STEER",
            ]
        }),
        json!({ "order": order }),
    );
    j.guard(
        "no queued-command seam was stored for the app's own messages",
        !order.iter().any(|k| k.starts_with("commandLifecycle")),
        json!({ "order": order }),
    );

    j.step("a waiting message can be withdrawn");
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_WITHDRAW hold the tool",
        "withdraw-turn",
    )
    .await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_LATE never mind",
        "withdrawn",
    )
    .await;
    let withdrawn = j
        .call(
            &client,
            Request::CancelQueuedMessage {
                session_id: session.id.clone(),
                client_message_id: "withdrawn".into(),
            },
        )
        .await
        .expect("cancel_queued_message");
    let mut turn = recv_until(&mut events, is_turn_done).await;
    if !turn.iter().any(is_withdrawal) {
        turn.extend(recv_until(&mut events, is_withdrawal).await);
    }
    // WHY: the server logs a withdrawal, and claude's output its tool's result, with no order between them.
    let (withdrawals, turn): (Vec<_>, Vec<_>) = turn.into_iter().partition(is_withdrawal);
    let told: Vec<&str> = withdrawals.iter().filter_map(lifecycle_id).collect();
    j.guard(
        "the harness confirms it was withdrawn",
        withdrawn == Value::Bool(true),
        json!({ "withdrawn": withdrawn }),
    );
    j.guard(
        "a withdrawn message never reaches the transcript",
        echo_index(&turn, Some("withdrawn")).is_none(),
        json!({ "events": shape(&turn) }),
    );
    j.guard(
        "a withdrawal the user asked for is not handed back to resend",
        told == ["withdrawn"] && !turn.iter().any(is_lifecycle),
        json!({ "events": shape(&turn), "withdrawn": told }),
    );
    let gone = j
        .call(
            &client,
            Request::CancelQueuedMessage {
                session_id: session.id.clone(),
                client_message_id: "mid-turn".into(),
            },
        )
        .await
        .expect("cancel_queued_message");
    j.guard(
        "a message already taken in cannot be withdrawn",
        gone == Value::Bool(false),
        json!({ "withdrawn": gone }),
    );

    j.step("a stop mid-tool ends the turn as interrupted");
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_STOP run the tool",
        "stop-turn",
    )
    .await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    j.call(
        &client,
        Request::InterruptSession {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("interrupt_session");
    let stopped = recv_until(&mut events, is_turn_done).await;
    let end = stopped.iter().rev().find_map(|e| match e {
        SessionEvent::TurnDone {
            turn_status,
            cut_by,
            ..
        } => Some((turn_status.as_deref(), *cut_by)),
        _ => None,
    });
    j.guard(
        "the turn reports interrupted by the user, not failed",
        end == Some((Some("interrupted"), Some(CutBy::User))),
        json!({ "end": end }),
    );

    client
        .announce_client(
            "desktop".into(),
            "e2e".into(),
            TARGETED_EVENTS.map(str::to_string).to_vec(),
        )
        .await
        .expect("announce_client");
    cut_or_join(&mut j, &client, &session.id, &mut events, "claude").await;

    j.step("claude: send now cuts in ahead of another client's waiting message");
    let other = server.connect().await;
    other
        .announce_client("other-desktop".into(), "e2e".into(), Vec::new())
        .await
        .expect("announce_client");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_CROWDED a long answer",
        "crowded",
    )
    .await;
    wait_for(&mut events, is_writing).await;
    enter(
        &mut j,
        &other,
        &session.id,
        "E2E_OTHERS too",
        "others-waits",
    )
    .await;
    let read = client
        .list_session_turns(session.id.clone(), LogCursor::Empty, 500)
        .await
        .expect("list_session_turns");
    let sent = client
        .send_message_now(
            session.id.clone(),
            "E2E_NOW stop, do this".into(),
            vec![],
            None,
            Some("ahead-of-others".into()),
            Some(read.rev),
        )
        .await;
    let refused = sent.err().map(|e| e.code);
    let heard = match refused {
        None => hear(&mut events, "ahead-of-others").await,
        Some(_) => Heard::default(),
    };
    j.guard(
        "it is not refused as stale, cuts the turn and is answered once",
        refused.is_none() && heard.cut_in(),
        json!({ "refused": refused, "heard": heard.report() }),
    );

    j.step("claude: a stop with a message queued ends the turn, then the message is answered");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_WRITES a long answer",
        "esc-turn",
    )
    .await;
    wait_for(&mut events, is_writing).await;
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_QUEUED and this",
        "esc-queued",
    )
    .await;
    client
        .interrupt_session(session.id.clone())
        .await
        .expect("interrupt_session");
    let heard = hear(&mut events, "esc-queued").await;
    j.guard(
        "the queued message opens the next turn once",
        heard.answered_after_a_stop(),
        heard.report(),
    );

    j.step("claude: a stop as a command moves aside leaves it counted until it ends");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_CUT_AS_IT_MOVES run the slow command",
        "gap-turn",
    )
    .await;
    wait_for(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_QUEUED how far is it?",
        "gap-queued",
    )
    .await;
    wait_for(
        &mut events,
        |e| matches!(e, SessionEvent::BackgroundTaskUpdate { status, .. } if status == "running"),
    )
    .await;
    client
        .interrupt_session(session.id.clone())
        .await
        .expect("interrupt_session");
    let heard = hear(&mut events, "gap-queued").await;
    let running = background_pending(&client, &session.id).await;
    let archive_refused_with_bg = client
        .set_session_archived(session.id.clone(), true)
        .await
        .err()
        .is_some_and(|e| e.code == "session_busy");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_HELLO is it done?",
        "gap-ended",
    )
    .await;
    hear(&mut events, "gap-ended").await;
    let ended = background_pending(&client, &session.id).await;
    j.guard(
        "claude's error result for the moved command does not end it, only its own finish does",
        heard.answered_after_a_stop()
            && running == Some(true)
            && archive_refused_with_bg
            && ended == Some(false),
        json!({
            "whileItRuns": running,
            "archiveRefusedWithBg": archive_refused_with_bg,
            "onceItEnds": ended,
            "heard": heard.report(),
        }),
    );
    let log = j
        .call(
            &client,
            Request::GetSessionLog {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("get_session_log");
    let causes = stored_causes(&log);
    j.guard(
        "the stored log says who cut each turn",
        causes
            == json!([
                null, null, null, "user", null, "send_now", null, "send_now", null, "send_now",
                null, "send_now", null, "user", null, "user", null, null
            ]),
        json!({ "cutBy": causes }),
    );

    j.step("claude: stopped work stays stopped when background commands end");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_CUT_SHORT a long answer",
        "cut-short",
    )
    .await;
    wait_for(&mut events, is_writing).await;
    client
        .interrupt_session(session.id.clone())
        .await
        .expect("interrupt_session");
    let stopped = next_turns(&mut events, 3).await;
    j.guard(
        "each command that ends is reported, and the stopped work only offered",
        stopped
            == [
                "[Request interrupted by user] interrupted",
                "E2E_OFFERS_1 completed",
                "E2E_OFFERS_2 completed",
            ],
        json!({ "turns": stopped }),
    );
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_THEN_ENDS carry on",
        "written-since",
    )
    .await;
    let written = next_turns(&mut events, 2).await;
    j.guard(
        "a message ends the stop: neither its turn nor a later command's is held back",
        written == ["E2E_REPLY completed", "E2E_GOES_ON_3 completed"],
        json!({ "turns": written }),
    );
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_DONE_FIRST a short answer",
        "done-first",
    )
    .await;
    wait_for(&mut events, is_writing).await;
    client
        .interrupt_session(session.id.clone())
        .await
        .expect("interrupt_session");
    let done = next_turns(&mut events, 2).await;
    j.guard(
        "a turn that ended by itself as the stop landed was not stopped",
        done == ["completed", "E2E_GOES_ON_4 completed"],
        json!({ "turns": done }),
    );
    let log = j
        .call(
            &client,
            Request::GetSessionLog {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("get_session_log")
        .to_string();
    let hooks = std::fs::read_to_string(&harness_log)
        .unwrap_or_default()
        .matches(r#""subtype":"initialize""#)
        .count();
    let shown = ["stopped work", "UserPromptSubmit", "hook_callback"]
        .iter()
        .any(|hidden| log.contains(hidden));
    j.guard(
        "one hook serves every stop, and none of it reaches the log",
        hooks == 1 && !shown,
        json!({ "hooks": hooks, "shown": shown }),
    );

    j.step("a message the harness held when its process ended stays in the log");
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_WITHDRAW hold the tool",
        "hold-turn",
    )
    .await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_HELD also run the tests",
        "held",
    )
    .await;
    j.call(
        &client,
        Request::KillSession {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("kill_session");
    let ended = recv_until(&mut events, |e| matches!(e, SessionEvent::Exited { .. })).await;
    let handed_back = ended.iter().any(|e| {
        matches!(e, SessionEvent::CommandLifecycle { command_uuid, state, .. } if command_uuid == "held" && state == "cancelled")
    });
    j.guard(
        "the client is told the held message was never taken in",
        handed_back,
        json!({ "events": shape(&ended) }),
    );
    let log = j
        .call(
            &client,
            Request::GetSessionLog {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("get_session_log");
    let named = log.as_array().is_some_and(|rows| {
        rows.iter().any(|r| {
            r["event"]["kind"] == "commandLifecycle"
                && r["event"]["commandUuid"] == "held"
                && r["event"]["state"] == "cancelled"
        })
    });
    j.guard(
        "the stored log names it, so a client that reads the log later hands it back too",
        named,
        json!({ "order": stored_order(&log) }),
    );

    j.step("a message sent while claude boots waits until claude can take it");
    let boot_slow = sandbox.root.join("boot-slow");
    std::fs::write(&boot_slow, "").expect("slow the boot");
    let (.., mut events) = client
        .resume_session_stream(session.id.clone(), None, None, None, None)
        .await
        .expect("resume_session");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_HELLO again",
        "boot-first",
    )
    .await;
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_HELLO once more",
        "boot-second",
    )
    .await;
    let heard = hear(&mut events, "boot-second").await;
    std::fs::remove_file(&boot_slow).expect("boot at once again");
    j.guard(
        "it is answered once, in the turn after the one claude booted for",
        heard.answered_next(),
        heard.report(),
    );

    j.step("a message sent while claude boots comes back if claude dies first");
    client
        .kill_session(session.id.clone())
        .await
        .expect("kill_session");
    recv_until(&mut events, |e| matches!(e, SessionEvent::Exited { .. })).await;
    std::fs::write(sandbox.root.join("boot-dies"), "").expect("fail the boot");
    let (.., mut events) = client
        .resume_session_stream(session.id.clone(), None, None, None, None)
        .await
        .expect("resume_session");
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_HELLO first",
        "lost-first",
    )
    .await;
    enter(
        &mut j,
        &client,
        &session.id,
        "E2E_HELLO second",
        "lost-second",
    )
    .await;
    let died = recv_until(&mut events, |e| matches!(e, SessionEvent::Exited { .. })).await;
    let handed_back = died.iter().any(|e| {
        matches!(e, SessionEvent::CommandLifecycle { command_uuid, state, .. } if command_uuid == "lost-second" && state == "cancelled")
    });
    let shown = echo_index(&died, Some("lost-second")).is_some();
    j.guard(
        "it is handed back, and never shows as sent",
        handed_back && !shown,
        json!({ "handedBack": handed_back, "shownAsSent": shown }),
    );
    std::fs::remove_file(sandbox.root.join("boot-dies")).expect("boot again");

    j.step("a codex session takes messages mid-turn the same way");
    let (codex, _prompt, _stream_id, mut codex_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_HELLO".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                client_message_id: Some("codex-first".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&codex.id, "$CODEX");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: codex.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    wait_for(&mut codex_events, is_turn_done).await;
    cut_or_join(&mut j, &client, &codex.id, &mut codex_events, "codex").await;

    j.step("codex: a stop with a message queued hands the message back before the turn ends");
    enter(
        &mut j,
        &client,
        &codex.id,
        "E2E_WRITES a long answer",
        "codex-esc-turn",
    )
    .await;
    wait_for(&mut codex_events, is_writing).await;
    enter(
        &mut j,
        &client,
        &codex.id,
        "E2E_QUEUED and this",
        "codex-esc-queued",
    )
    .await;
    client
        .interrupt_session(codex.id.clone())
        .await
        .expect("interrupt_session");
    let heard = hear_stop(&mut codex_events, "codex-esc-queued").await;
    j.guard(
        "it comes back unread, for the app to send as the next turn",
        heard.stopped_and_handed_back(),
        heard.report(),
    );

    j.step("a stopped Ship turn sends no follow-up");
    let (ship, _prompt, _stream_id, mut ship_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::Ship,
            "E2E_STOP ship it".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                client_message_id: Some("ship-turn".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&ship.id, "$SHIP");
    // A Ship launch returns only once its first turn has ended, so the stop runs beside it.
    let stop = async {
        recv_until(&mut ship_events, |e| {
            matches!(e, SessionEvent::ToolUse { .. })
        })
        .await;
        client
            .interrupt_session(ship.id.clone())
            .await
            .expect("interrupt_session");
        recv_until(&mut ship_events, is_turn_done).await;
        quiet(&mut ship_events).await
    };
    let (launched, after) = tokio::join!(client.launch_and_converse(ship.id.clone()), stop);
    launched.expect("launch_and_converse");
    let followed = after
        .iter()
        .any(|e| matches!(e, SessionEvent::UserMessage { .. }));
    j.guard(
        "no describe turn starts after the stop",
        !followed,
        json!({ "followUpSent": followed }),
    );

    j.step("a Ship turn cut by a send now still sends its follow-up, after the answer");
    let (ship, _prompt, _stream_id, mut ship_events) = client
        .start_stage_session_stream(
            ws,
            Stage::Ship,
            "E2E_LONG ship it".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                client_message_id: Some("ship-again".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&ship.id, "$SHIP_2");
    let correct = async {
        recv_until(&mut ship_events, |e| {
            matches!(e, SessionEvent::ToolUse { .. })
        })
        .await;
        client
            .send_message_now(
                ship.id.clone(),
                "E2E_NOW mention the ticket too".into(),
                vec![],
                None,
                Some("ship-now".into()),
                None,
            )
            .await
            .expect("send_message_now");
        let mut turns = Vec::new();
        for _ in 0..3 {
            let turn = recv_until(&mut ship_events, is_turn_done).await;
            turns.extend(turn.into_iter().filter_map(|e| match e {
                SessionEvent::UserMessage { text, .. } => Some(first_word(&text)),
                SessionEvent::TurnDone { turn_status, .. } => turn_status,
                _ => None,
            }));
        }
        turns
    };
    let (launched, turns) = tokio::join!(client.launch_and_converse(ship.id.clone()), correct);
    launched.expect("launch_and_converse");
    j.guard(
        "the cut turn, the answer, then the describe turn",
        turns
            == [
                "interrupted",
                "E2E_NOW",
                "completed",
                "/describe_pr",
                "completed",
            ],
        json!({ "turns": turns }),
    );

    j.finish();
}

async fn send(j: &mut Journey, client: &RpcClient, session_id: &str, text: &str, id: &str) {
    j.call(
        client,
        Request::SendUserMessage {
            session_id: session_id.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: Some(id.into()),
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
}

async fn next_turns(events: &mut EventStream<SessionEvent>, count: usize) -> Vec<String> {
    let mut turns = Vec::new();
    while turns.len() < count {
        let seen = recv_until(events, is_turn_done).await;
        let Some(SessionEvent::TurnDone { turn_status, .. }) = seen.last() else {
            break;
        };
        let replies = seen.iter().filter_map(|event| match event {
            SessionEvent::AssistantText { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let turn: Vec<&str> = replies.chain(turn_status.as_deref()).collect();
        turns.push(turn.join(" "));
    }
    turns
}

fn first_word(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn stored_causes(log: &Value) -> Value {
    log.as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["event"]["kind"] == "turnDone")
        .map(|row| row["event"]["cutBy"].clone())
        .collect()
}

fn is_turn_done(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::TurnDone { .. })
}

fn is_withdrawal(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::CommandLifecycle { state, .. } if state == "withdrawn")
}

fn lifecycle_id(e: &SessionEvent) -> Option<&str> {
    match e {
        SessionEvent::CommandLifecycle { command_uuid, .. } => Some(command_uuid),
        _ => None,
    }
}

fn is_lifecycle(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::CommandLifecycle { .. })
}

fn echo_index(events: &[SessionEvent], id: Option<&str>) -> Option<usize> {
    events.iter().position(|e| {
        matches!(e, SessionEvent::UserMessage { client_message_id, .. } if client_message_id.as_deref() == id)
    })
}

/// Kinds in arrival order, user messages tagged with their id; partial text is noise.
fn shape(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| !matches!(e, SessionEvent::PartialText { .. }))
        .map(|e| match e {
            SessionEvent::UserMessage {
                client_message_id, ..
            } => format!(
                "userMessage:{}",
                client_message_id.as_deref().unwrap_or("-")
            ),
            SessionEvent::AssistantText { text, .. } => format!("assistantText:{text}"),
            other => other.kind().to_string(),
        })
        .collect()
}

fn stored_order(log: &Value) -> Vec<String> {
    log.as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["event"]["state"] != "withdrawn")
                .filter_map(|r| {
                    let event = r.get("event")?;
                    let kind = event.get("kind").and_then(Value::as_str)?;
                    Some(match kind {
                        "userMessage" => format!(
                            "userMessage:{}",
                            event
                                .get("clientMessageId")
                                .and_then(Value::as_str)
                                .unwrap_or("-")
                        ),
                        "assistantText" => format!(
                            "assistantText:{}",
                            event
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        ),
                        other => other.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn recv_until(
    events: &mut EventStream<SessionEvent>,
    stop: impl Fn(&SessionEvent) -> bool,
) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            let done = stop(&event);
            seen.push(event);
            if done {
                return;
            }
        }
    })
    .await;
    seen
}

/// What else arrives once the turn has ended: a second turn would show here.
async fn quiet(events: &mut EventStream<SessionEvent>) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(QUIET, events.recv()).await {
        seen.push(event);
    }
    seen
}

async fn kill_and_wait_ended(
    client: &RpcClient,
    events: &mut EventStream<SessionEvent>,
    session_id: &str,
) {
    client
        .kill_session(session_id.to_string())
        .await
        .expect("kill_session");
    let _ = recv_until(events, |e| matches!(e, SessionEvent::Exited { .. })).await;
}

async fn wait_for_ask_or_done(
    events: &mut EventStream<SessionEvent>,
) -> (Vec<SessionEvent>, Option<String>) {
    let seen = recv_until(events, |e| {
        matches!(
            e,
            SessionEvent::PermissionAsk { .. } | SessionEvent::TurnDone { .. }
        )
    })
    .await;
    let req_id = seen.iter().find_map(|e| match e {
        SessionEvent::PermissionAsk { request_id, .. } => Some(request_id.clone()),
        _ => None,
    });
    (seen, req_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_auto_review_chat() {
    let sandbox = Sandbox::new();
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("codex_auto_review_chat", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut runtime_events = client.take_events().expect("runtime events");
    j.call(
        &client,
        Request::AnnounceClient {
            client_id: "desktop-a".into(),
            device: "device-a".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");

    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Codex chat auto review").await;
    let ws = text(&view, "/item/id");

    j.step("codex chat in Auto asks the person on start, resume, mode switch, and old auto_review rollout");
    let (auto_session, _prompt, _stream_id, mut auto_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_REVIEWER_ASK".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(PermissionMode::Auto),
                client_message_id: Some("auto-start-ask".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start codex auto");
    j.alias(&auto_session.id, "$CODEX_AUTO");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: auto_session.id.clone(),
        },
    )
    .await
    .expect("launch codex auto");
    let (_seen, start_req) = wait_for_ask_or_done(&mut auto_events).await;
    let start_done = if let Some(req) = &start_req {
        j.call(
            &client,
            Request::RespondPermission {
                session_id: auto_session.id.clone(),
                request_id: req.clone(),
                allow: true,
                message: None,
            },
        )
        .await
        .expect("approve auto start");
        recv_until(&mut auto_events, is_turn_done)
            .await
            .iter()
            .any(is_turn_done)
    } else {
        false
    };

    kill_and_wait_ended(&client, &mut auto_events, &auto_session.id).await;
    drop(auto_events);
    let (_, _, _, mut resumed_events) = client
        .resume_session_stream(
            auto_session.id.clone(),
            None,
            None,
            Some(PermissionMode::Auto),
            None,
        )
        .await
        .expect("resume auto session");
    send(
        &mut j,
        &client,
        &auto_session.id,
        "E2E_REVIEWER_ASK",
        "auto-resume-ask",
    )
    .await;
    let (_seen, resume_req) = wait_for_ask_or_done(&mut resumed_events).await;
    let resume_done = if let Some(req) = &resume_req {
        j.call(
            &client,
            Request::RespondPermission {
                session_id: auto_session.id.clone(),
                request_id: req.clone(),
                allow: true,
                message: None,
            },
        )
        .await
        .expect("approve auto resume");
        recv_until(&mut resumed_events, is_turn_done)
            .await
            .iter()
            .any(is_turn_done)
    } else {
        false
    };

    drop(resumed_events);
    let _ = client
        .restart_session_stream(
            auto_session.id.clone(),
            None,
            None,
            Some(PermissionMode::AcceptEdits),
        )
        .await
        .expect("restart to acceptEdits");
    let (_, _, _, mut switched_events) = client
        .restart_session_stream(
            auto_session.id.clone(),
            None,
            None,
            Some(PermissionMode::Auto),
        )
        .await
        .expect("restart back to auto");
    send(
        &mut j,
        &client,
        &auto_session.id,
        "E2E_REVIEWER_ASK",
        "auto-switch-ask",
    )
    .await;
    let (_seen, switch_req) = wait_for_ask_or_done(&mut switched_events).await;
    let switch_done = if let Some(req) = &switch_req {
        j.call(
            &client,
            Request::RespondPermission {
                session_id: auto_session.id.clone(),
                request_id: req.clone(),
                allow: true,
                message: None,
            },
        )
        .await
        .expect("approve auto switch");
        recv_until(&mut switched_events, is_turn_done)
            .await
            .iter()
            .any(is_turn_done)
    } else {
        false
    };

    kill_and_wait_ended(&client, &mut switched_events, &auto_session.id).await;
    drop(switched_events);
    codex_lead_stub::write_control(&sandbox, "saved-reviewer", "auto_review");
    let (_, _, _, mut legacy_events) = client
        .resume_session_stream(
            auto_session.id.clone(),
            None,
            None,
            Some(PermissionMode::Auto),
            None,
        )
        .await
        .expect("resume old auto_review rollout");
    codex_lead_stub::clear_control(&sandbox, "saved-reviewer");
    send(
        &mut j,
        &client,
        &auto_session.id,
        "E2E_REVIEWER_ASK",
        "auto-legacy-ask",
    )
    .await;
    let (_seen, legacy_req) = wait_for_ask_or_done(&mut legacy_events).await;
    let legacy_done = if let Some(req) = &legacy_req {
        j.call(
            &client,
            Request::RespondPermission {
                session_id: auto_session.id.clone(),
                request_id: req.clone(),
                allow: true,
                message: None,
            },
        )
        .await
        .expect("approve legacy resume");
        recv_until(&mut legacy_events, is_turn_done)
            .await
            .iter()
            .any(is_turn_done)
    } else {
        false
    };
    kill_and_wait_ended(&client, &mut legacy_events, &auto_session.id).await;
    drop(legacy_events);
    j.guard(
        "Auto chat asks the person on start, resume, mid-chat mode switch, and resumed auto_review rollout",
        start_req.is_some()
            && start_done
            && resume_req.is_some()
            && resume_done
            && switch_req.is_some()
            && switch_done
            && legacy_req.is_some()
            && legacy_done,
        json!({
            "startAsked": start_req.is_some(),
            "startDone": start_done,
            "resumeAsked": resume_req.is_some(),
            "resumeDone": resume_done,
            "switchAsked": switch_req.is_some(),
            "switchDone": switch_done,
            "legacyAsked": legacy_req.is_some(),
            "legacyDone": legacy_done,
        }),
    );

    j.step("codex chat: older codex rejecting approvalsReviewer still starts cleanly");
    codex_lead_stub::set_control(&sandbox, "reject-approvals-reviewer");
    let (old_session, _, _, mut old_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "hello older codex".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(PermissionMode::Auto),
                client_message_id: Some("old-codex-turn".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start old codex");
    j.alias(&old_session.id, "$CODEX_OLD");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: old_session.id.clone(),
        },
    )
    .await
    .expect("launch old codex");
    let old_turn = recv_until(&mut old_events, is_turn_done).await;
    kill_and_wait_ended(&client, &mut old_events, &old_session.id).await;
    drop(old_events);
    codex_lead_stub::clear_control(&sandbox, "reject-approvals-reviewer");
    j.guard(
        "codex that rejects approvalsReviewer starts and completes its turn",
        old_turn.iter().any(is_turn_done),
        json!({ "events": shape(&old_turn) }),
    );

    j.step("codex chat: managed auto-review requirement still wins");
    codex_lead_stub::set_control(&sandbox, "auto-review-required");
    let (req_session, _, _, mut req_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_REVIEWER_ASK".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(PermissionMode::Auto),
                client_message_id: Some("managed-req-turn".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start managed req chat");
    j.alias(&req_session.id, "$CODEX_MANAGED");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: req_session.id.clone(),
        },
    )
    .await
    .expect("launch managed req chat");
    let req_turn = recv_until(&mut req_events, is_turn_done).await;
    kill_and_wait_ended(&client, &mut req_events, &req_session.id).await;
    drop(req_events);
    codex_lead_stub::clear_control(&sandbox, "auto-review-required");
    let req_saw_ask = req_turn
        .iter()
        .any(|e| matches!(e, SessionEvent::PermissionAsk { .. }));
    j.guard(
        "managed requirement keeps auto_review without raising PermissionAsk",
        !req_saw_ask && req_turn.iter().any(is_turn_done),
        json!({ "sawAsk": req_saw_ask, "events": shape(&req_turn) }),
    );

    let codex_config = sandbox.home.join(".codex").join("config.toml");
    std::fs::create_dir_all(codex_config.parent().expect("codex home")).expect("codex home");
    std::fs::write(&codex_config, "approvals_reviewer = \"auto_review\"\n")
        .expect("write user codex config");

    j.step("codex chat: user config auto_review wins and settled ask never asks");
    let _ = std::iter::from_fn(|| runtime_events.try_recv().ok()).count();
    let (session, _prompt, _stream_id, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_REVIEWER_ASK".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(PermissionMode::Auto),
                client_message_id: Some("auto-review-turn".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$CODEX_CHAT");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let turn = recv_until(&mut events, is_turn_done).await;
    let saw_ask = turn
        .iter()
        .any(|e| matches!(e, SessionEvent::PermissionAsk { .. }));
    let saw_lifecycle_ask = std::iter::from_fn(|| runtime_events.try_recv().ok()).any(|e| {
        matches!(
            e,
            hyprlayer_e2e::RuntimeEvent::SessionLifecycle {
                session_id,
                state: hyprlayer_core::models::SessionState::AwaitingPermission,
                ..
            } if session_id == session.id
        )
    });
    j.guard(
        "auto-reviewed turn completes with no PermissionAsk and no AwaitingPermission lifecycle",
        !saw_ask && !saw_lifecycle_ask && turn.iter().any(is_turn_done),
        json!({
            "sawAsk": saw_ask,
            "sawLifecycleAsk": saw_lifecycle_ask,
            "events": shape(&turn),
        }),
    );

    j.step("codex chat: late handover raises PermissionAsk and completes once answered");
    send(
        &mut j,
        &client,
        &session.id,
        "E2E_AUTO_HANDOVER",
        "auto-handover-turn",
    )
    .await;
    let asked = recv_until(&mut events, |e| {
        matches!(e, SessionEvent::PermissionAsk { .. })
    })
    .await;
    let request_id = asked.iter().find_map(|e| match e {
        SessionEvent::PermissionAsk { request_id, .. } => Some(request_id.clone()),
        _ => None,
    });
    let lifecycle_asked = hyprlayer_e2e::events_until(&mut runtime_events, IO, |e| {
        matches!(
            e,
            hyprlayer_e2e::RuntimeEvent::SessionLifecycle {
                session_id,
                state: hyprlayer_core::models::SessionState::AwaitingPermission,
                ..
            } if session_id == &session.id
        )
    })
    .await
    .iter()
    .any(|e| {
        matches!(
            e,
            hyprlayer_e2e::RuntimeEvent::SessionLifecycle {
                session_id,
                state: hyprlayer_core::models::SessionState::AwaitingPermission,
                ..
            } if session_id == &session.id
        )
    });
    if let Some(req) = &request_id {
        j.call(
            &client,
            Request::RespondPermission {
                session_id: session.id.clone(),
                request_id: req.clone(),
                allow: true,
                message: None,
            },
        )
        .await
        .expect("respond_permission");
    }
    let finished = recv_until(&mut events, is_turn_done).await;
    j.guard(
        "late handover raises PermissionAsk and AwaitingPermission, then finishes after approval",
        request_id.is_some()
            && lifecycle_asked
            && finished
                .iter()
                .any(|e| matches!(e, SessionEvent::PermissionResolved { allow: true, .. }))
            && finished.iter().any(is_turn_done),
        json!({
            "asked": request_id.is_some(),
            "lifecycleAsked": lifecycle_asked,
            "finished": shape(&finished),
        }),
    );

    j.step("shutdown");
    drop(events);
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}
