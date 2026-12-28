//! An OpenCode 2 session resumed after a server restart, or relaunched on another model,
//! continues the same OpenCode session, so the model keeps the earlier turns. When OpenCode
//! no longer has it, the resume starts a new one and says so. Mid-turn messages are steered in,
//! stops withdraw what OpenCode has not read, and an OpenCode 1 binary is refused.

use std::collections::BTreeMap;
use std::time::Duration;

use hyprlayer_core::models::{CutBy, ExitOutcome, QuestionAnswers};
use hyprlayer_core::{Harness, LogCursor, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::mid_turn::{cut_or_join, is_writing, send_now, wait_for};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, eventually, json, text};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;
use tokio::time::Instant;

const IO: Duration = Duration::from_secs(20);
const NONCE: &str = "NONCE-7Q2X";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_resume() {
    let sandbox = Sandbox::new();
    let stub = env!("CARGO_BIN_EXE_opencode_stub");
    sandbox.stage_tool("opencode", &format!("#!/bin/sh\nexec '{stub}' \"$@\"\n"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("opencode_resume", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "OpenCode resume").await;
    let ws = text(&view, "/item/id");

    j.step("start an OpenCode session and tell it a nonce");
    let (session, prompt, _stream_id, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            format!("Remember {NONCE}."),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let id = session.id.clone();
    j.alias(&id, "$S");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let (_, first) = turn(&mut events, &prompt).await;
    let opened = harness_session(&mut j, &client, &ws, &id).await;
    j.alias(&opened, "$OPENCODE_SESSION");
    j.guard(
        "the first turn runs in a new OpenCode session",
        first.as_deref() == Some("model=stub-free earlier=[]") && opened.starts_with("ses_"),
        json!({ "reply": first, "harnessSession": opened }),
    );

    j.step("a resume after a server restart continues the same OpenCode session");
    drop(events);
    let stopped = server.shutdown(&client).await;
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut events = resume(&client, &id).await;
    let asked = "What was the nonce?";
    send(&mut j, &client, &id, asked).await;
    let (_, after_restart) = turn(&mut events, asked).await;
    let resumed = harness_session(&mut j, &client, &ws, &id).await;
    j.guard(
        "the resumed turn sees the first turn's nonce in the same OpenCode session",
        stopped.status.success()
            && resumed == opened
            && recalls(&after_restart)
            && model_of(&after_restart) == Some("stub-free"),
        json!({ "reply": after_restart, "harnessSession": resumed }),
    );

    j.step("a restart on another model continues it on that model");
    drop(events);
    let (_, _, _, mut events) = client
        .restart_session_stream(
            id.clone(),
            Some("opencode/stub-other-free".into()),
            None,
            None,
        )
        .await
        .expect("restart_session");
    let again = "Repeat the nonce.";
    send(&mut j, &client, &id, again).await;
    let (_, switched) = turn(&mut events, again).await;
    let restarted = harness_session(&mut j, &client, &ws, &id).await;
    j.guard(
        "the turn runs on the new model and still sees the nonce",
        restarted == opened && recalls(&switched) && model_of(&switched) == Some("stub-other-free"),
        json!({ "reply": switched, "harnessSession": restarted }),
    );

    j.step("a relaunch right after a turn ends the next turn once, with its own reply");
    let before = "One more before the relaunch.";
    send(&mut j, &client, &id, before).await;
    turn(&mut events, before).await;
    drop(events);
    let mut events = restart(&client, &id).await;
    let first = "First after the relaunch.";
    send(&mut j, &client, &id, first).await;
    let (_, relaunched) = turn(&mut events, first).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1500)).await;
    j.guard(
        "the first turn after the relaunch ends once, with its own reply",
        recalls(&relaunched) && extra == 0,
        json!({ "reply": relaunched, "laterTurnEnds": extra }),
    );

    // The relaunch's stop is slow to land; the next send waits for it rather than being stopped.
    j.step("a send right after a mid-turn relaunch waits for the stop of the turn it replaced");
    stub_delays(&sandbox, json!({ "reply": 2000, "abortDelay": 800 }));
    let long = "A long turn.";
    send(&mut j, &client, &id, long).await;
    sent(&mut events, long).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(events);
    let mut events = restart(&client, &id).await;
    stub_delays(&sandbox, json!({}));
    let next = "First after the mid-turn restart.";
    send(&mut j, &client, &id, next).await;
    let (seen, after_abort) = turn(&mut events, next).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1500)).await;
    j.guard(
        "the turn ends once, completed, with its own reply",
        recalls(&after_abort) && status_of(&seen).as_deref() == Some("completed") && extra == 0,
        json!({ "reply": after_abort, "turnStatus": status_of(&seen), "laterTurnEnds": extra }),
    );

    j.step("a message sent mid-turn is steered into the running turn and echoed when OpenCode reads it");
    stub_delays(&sandbox, json!({ "reply": 1500 }));
    let running = "A turn to steer into.";
    send(&mut j, &client, &id, running).await;
    sent(&mut events, running).await;
    let steer = "Steered in mid-turn.";
    send_steer(&mut j, &client, &id, steer, "steer-read").await;
    let steered = steered_turn(&mut events, steer).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the steer's echo follows the first reply, its own reply follows it, and the turn ends once",
        steered.echo_after_reply && steered.replied && steered.turn_ends == 1,
        json!({ "echoAfterFirstReply": steered.echo_after_reply, "steerReplied": steered.replied,
                "turnEnds": steered.turn_ends }),
    );

    j.step("a stop withdraws a steer OpenCode has not read and hands it back before the turn ends");
    stub_delays(&sandbox, json!({ "reply": 2000 }));
    let stopped_long = "A turn stopped with a steer waiting.";
    send(&mut j, &client, &id, stopped_long).await;
    sent(&mut events, stopped_long).await;
    send_steer(&mut j, &client, &id, "Never read.", "steer-withdrawn").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let back = hand_back(&mut events, "steer-withdrawn").await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the steer comes back cancelled and unechoed, ahead of the interrupted end",
        back.cancelled_before_end
            && !back.echoed
            && back.status.as_deref() == Some("interrupted")
            && back.cut_by == Some(CutBy::User),
        json!({ "cancelledBeforeEnd": back.cancelled_before_end, "echoed": back.echoed,
                "turnStatus": back.status, "cutBy": back.cut_by }),
    );

    j.step("stopped work stays stopped when a background command ends");
    let stub_file = |name: &str| sandbox.app_data.join("opencode/opencode-stub").join(name);
    let told = |text: &str| {
        std::fs::read_to_string(stub_file(&format!("sessions/{opened}.json")))
            .unwrap_or_default()
            .matches(text)
            .count()
    };
    let notes = || told("do not start or go on with the stopped work");
    stub_delays(&sandbox, json!({ "reply": 2000 }));
    let cut_short = "A turn stopped with a command in the background.";
    send(&mut j, &client, &id, cut_short).await;
    sent(&mut events, cut_short).await;
    // WHY: the driver asks for the last stop's jobs, and posts its note, before it posts this message.
    eventually(IO, || told(cut_short) > 0).await;
    let without_job = notes();
    stub_delays(&sandbox, json!({ "reply": 2000, "job": true }));
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let stopped = turn_status(&mut events).await;
    let noted = eventually(IO, || notes() == 1).await;
    let restarted = turn_ends(&mut events, Duration::from_millis(500)).await;
    j.guard(
        "the stop leaves one note, which starts nothing, and a stop with nothing in the background leaves none",
        stopped.as_deref() == Some("interrupted") && without_job == 0 && noted && restarted == 0,
        json!({ "turnStatus": stopped, "notesWithoutJob": without_job, "noted": noted, "turnsAfter": restarted }),
    );
    std::fs::write(stub_file("job-release"), "").expect("end the background command");
    let reported = turn_replies(&mut events).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the command that ends is reported, and the stopped work only offered",
        reported == ["STUB_OFFERS to go on"],
        json!({ "replies": reported }),
    );
    let (_, went_on) = {
        send(&mut j, &client, &id, "Go on.").await;
        turn(&mut events, "Go on.").await
    };
    let log = client
        .get_session_log(id.clone())
        .await
        .map(|log| serde_json::to_string(&log).unwrap_or_default())
        .expect("get_session_log");
    let shown = ["stopped work", "system-reminder"]
        .iter()
        .any(|hidden| log.contains(hidden));
    j.guard(
        "the next message is answered as usual, and the log never shows the note",
        went_on.is_some_and(|reply| reply.starts_with("model=")) && !shown,
        json!({ "shown": shown }),
    );

    j.step("a relaunch that ends the stopped turn before the stop does still leaves the note");
    std::fs::remove_file(stub_file("job-release")).expect("a new background command");
    stub_delays(
        &sandbox,
        json!({ "reply": 2000, "job": true, "abortDelay": 800 }),
    );
    let raced = "A turn stopped as another client relaunches.";
    send(&mut j, &client, &id, raced).await;
    sent(&mut events, raced).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    tokio::time::sleep(Duration::from_millis(200)).await;
    stub_delays(&sandbox, json!({ "reply": 2000, "job": true }));
    drop(events);
    let mut events = restart(&client, &id).await;
    let noted = eventually(IO, || notes() == 2).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    std::fs::write(stub_file("job-release"), "").expect("end the background command");
    let reported = turn_replies(&mut events).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the relaunched session reports the command that ends, and only offers the stopped work",
        noted && notes() == 2 && reported == ["STUB_OFFERS to go on"],
        json!({ "noted": noted, "replies": reported }),
    );

    j.step("a stop with only a subagent's command running leaves the note too");
    let (reported, counted) = {
        let before = notes();
        let subagents = json!({ "reply": 2000, "job": true, "subagentsJob": true });
        stop_with_job(&mut j, &client, &sandbox, &id, &mut events, subagents).await;
        let counted = eventually(IO, || notes() == before + 1).await;
        std::fs::write(stub_file("job-release"), "").expect("end the background command");
        (turn_replies(&mut events).await, counted)
    };
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the subagent's command that ends is reported, and the stopped work only offered",
        counted && reported == ["STUB_OFFERS to go on"],
        json!({ "noted": counted, "replies": reported }),
    );

    j.step("a stop, then /compact, answers nothing, and the stop outlasts it");
    let mut compacted = Vec::new();
    for ends_during in [false, true] {
        let job = json!({ "reply": 2000, "job": true, "compact": 800 });
        stop_with_job(&mut j, &client, &sandbox, &id, &mut events, job).await;
        send(&mut j, &client, &id, "/compact").await;
        sent(&mut events, "/compact").await;
        let quiet = match ends_during {
            true => Vec::new(),
            false => turn_replies(&mut events).await,
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::write(stub_file("job-release"), "").expect("end the background command");
        let reported = turn_replies(&mut events).await;
        compacted
            .push(json!({ "endsDuring": ends_during, "answered": quiet, "reported": reported }));
    }
    stub_delays(&sandbox, json!({}));
    let offers = json!(["STUB_OFFERS to go on"]);
    j.guard(
        "nothing answers the note, and a command that ends after the compaction or during it is only reported",
        compacted.iter().all(|run| run["answered"] == json!([]) && run["reported"] == offers),
        json!({ "runs": compacted }),
    );

    j.step("a notice from hyprlayer does not end a stop, and what the user writes does");
    stub_delays(&sandbox, json!({ "reply": 2000 }));
    let idle_stop = "A turn stopped with nothing in the background.";
    send(&mut j, &client, &id, idle_stop).await;
    sent(&mut events, idle_stop).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    turn_status(&mut events).await;
    stub_delays(&sandbox, json!({}));
    let mut said = Vec::new();
    for text in [
        "[from hyprlayer]\n\nThe first notice.",
        "[from hyprlayer]\n\nThe second notice.",
        "The user writes.",
        "[from hyprlayer]\n\nThe third notice.",
    ] {
        let before = notes();
        send(&mut j, &client, &id, text).await;
        turn(&mut events, text).await;
        said.push(notes() - before);
    }
    j.guard(
        "the first notice after the stop brings the note, once",
        said == [1, 0, 0, 0],
        json!({ "notes": said }),
    );

    j.step("a turn whose permission the user denies ends, as OpenCode 2 ends it: interrupted");
    stub_delays(&sandbox, json!({ "ask": true }));
    send(&mut j, &client, &id, "Run a command.").await;
    let request_id = permission_ask(&mut events).await;
    j.call(
        &client,
        Request::RespondPermission {
            session_id: id.clone(),
            request_id: request_id.clone().unwrap_or_default(),
            allow: false,
            message: None,
        },
    )
    .await
    .expect("respond_permission");
    let ended = turn_status(&mut events).await;
    j.guard(
        "the denied turn ends as interrupted",
        request_id.is_some() && ended.as_deref() == Some("interrupted"),
        json!({ "asked": request_id.is_some(), "turnStatus": ended }),
    );

    j.step("a subagent's permission ask shows, and allowing it lets the turn finish");
    stub_delays(&sandbox, json!({ "ask": true, "child": true }));
    send(&mut j, &client, &id, "Have a subagent run a command.").await;
    let delegated = permission_ask(&mut events).await;
    if let Some(request_id) = &delegated {
        client
            .respond_permission(id.clone(), request_id.clone(), true, None)
            .await
            .expect("respond_permission");
    }
    let ended = turn_status(&mut events).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the subagent's ask reaches the user, and the allowed turn completes",
        delegated.is_some() && ended.as_deref() == Some("completed"),
        json!({ "asked": delegated.is_some(), "turnStatus": ended }),
    );

    j.step("a tail read carries the asks OpenCode still waits on, until they end");
    stub_delays(
        &sandbox,
        json!({ "question": true, "ask": true, "aside": true }),
    );
    send(&mut j, &client, &id, "Ask, then run a command.").await;
    let question = ask_behind_aside(&mut events).await;
    let question_carried =
        open_asks(&client, &id).await == question.iter().cloned().collect::<Vec<_>>();
    let mut answers = BTreeMap::new();
    answers.insert("Proceed?".to_string(), "Yes".to_string());
    client
        .answer_question(
            id.clone(),
            question.clone().unwrap_or_default(),
            QuestionAnswers(answers),
        )
        .await
        .expect("answer_question");
    let permission = ask_behind_aside(&mut events).await;
    let permission_carried =
        open_asks(&client, &id).await == permission.iter().cloned().collect::<Vec<_>>();
    client
        .respond_permission(
            id.clone(),
            permission.clone().unwrap_or_default(),
            true,
            None,
        )
        .await
        .expect("respond_permission");
    let answered = open_asks(&client, &id).await.is_empty();
    let ended = turn_status(&mut events).await;
    stub_delays(&sandbox, json!({ "ask": true, "aside": true }));
    send(&mut j, &client, &id, "Run a command you'll be stopped on.").await;
    let cancelled = ask_behind_aside(&mut events).await;
    let cancel_carried =
        open_asks(&client, &id).await == cancelled.iter().cloned().collect::<Vec<_>>();
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let dropped = open_asks(&client, &id).await.is_empty();
    let stopped = turn_status(&mut events).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "each ask is carried while it waits, and dropped once answered or cancelled",
        question.is_some()
            && question_carried
            && permission.is_some()
            && permission_carried
            && answered
            && ended.as_deref() == Some("completed")
            && cancelled.is_some()
            && cancel_carried
            && dropped
            && stopped.as_deref() == Some("interrupted"),
        json!({
            "questionCarried": question_carried,
            "permissionCarried": permission_carried,
            "answeredDropped": answered,
            "turnStatus": ended,
            "cancelCarried": cancel_carried,
            "cancelDropped": dropped,
            "cancelledStatus": stopped,
        }),
    );

    j.step("the log closes each ask once: answered, denied, or cancelled by a stop");
    client
        .announce_client(
            "desktop".into(),
            "e2e".into(),
            TARGETED_EVENTS.map(str::to_string).to_vec(),
        )
        .await
        .expect("announce_client");
    let named = [
        (request_id, "denied"),
        (delegated, "subagent"),
        (question, "question"),
        (permission, "permission"),
        (cancelled, "cancelled"),
    ];
    let closed: Vec<serde_json::Value> = client
        .get_session_log(id.clone())
        .await
        .expect("get_session_log")
        .into_iter()
        .filter(|e| matches!(e.kind.as_str(), "permissionResolved" | "questionAnswered"))
        .filter_map(|e| serde_json::to_value(e.event).ok())
        .map(|mut row| {
            let ask = named
                .iter()
                .find(|(id, _)| id.as_deref() == row["requestId"].as_str())
                .map_or("unknown", |(_, name)| *name);
            row["requestId"] = json!(ask);
            row
        })
        .collect();
    j.guard(
        "each ask has one closing row, with how it closed",
        closed
            == [
                json!({ "kind": "permissionResolved", "requestId": "denied", "allow": false, "withdrawn": false, "by": null }),
                json!({ "kind": "permissionResolved", "requestId": "subagent", "allow": true, "withdrawn": false, "by": null }),
                json!({ "kind": "questionAnswered", "requestId": "question", "by": null }),
                json!({ "kind": "permissionResolved", "requestId": "permission", "allow": true, "withdrawn": false, "by": null }),
                json!({ "kind": "permissionResolved", "requestId": "cancelled", "allow": false, "withdrawn": true, "by": null }),
            ],
        json!({ "closed": closed }),
    );

    j.step("what waits while an ask is open is read once the user refuses the ask");
    for (ask, parks) in [("ask", true), ("question", true), ("ask", false)] {
        stub_delays(&sandbox, json!({ ask: true, "parks": parks }));
        send(&mut j, &client, &id, "Ask, with messages waiting.").await;
        let request = open_ask(&mut events).await.unwrap_or_default();
        stub_delays(&sandbox, json!({ "parks": parks }));
        let waiting = ["Waited out the ask.", "Waited out the ask too."];
        for text in waiting {
            let cmid = format!("{ask} {parks} {text}");
            send_steer(&mut j, &client, &id, text, &cmid).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        refuse(&client, &id, ask, &request).await;
        let heard = heard(&mut events, 6).await;
        let kept = if parks {
            "left waiting"
        } else {
            "read by OpenCode"
        };
        j.guard(
            &format!("after a refused {ask}, each message {kept} is read once, in order"),
            heard
                == [
                    "end: interrupted".to_string(),
                    format!("sent: {}", waiting[0]),
                    "reply".into(),
                    format!("sent: {}", waiting[1]),
                    "reply".into(),
                    "end: completed".into(),
                ],
            json!({ "heard": heard }),
        );
    }

    j.step("a stop pressed as an ask is refused leaves nothing running");
    stub_delays(&sandbox, json!({ "ask": true, "parks": true }));
    send(&mut j, &client, &id, "Ask, then be stopped.").await;
    let request = open_ask(&mut events).await.unwrap_or_default();
    stub_delays(&sandbox, json!({ "parks": true, "reply": 1500 }));
    send_steer(&mut j, &client, &id, "Stopped with the ask.", "stopped-ask").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    refuse(&client, &id, "ask", &request).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let replies = replies_within(&mut events, Duration::from_secs(4)).await;
    stub_delays(&sandbox, json!({}));
    let waiting = stub_inbox(&sandbox, &opened);
    j.guard(
        "the waiting message is not answered, and none is left for a later run",
        replies == 0 && waiting == 0,
        json!({ "replies": replies, "leftWaiting": waiting }),
    );

    j.step("a message sent now is read though the run it went to failed, and one behind it is handed back");
    stub_delays(&sandbox, json!({ "reply": 20000 }));
    let cut = "A turn cut for a waiting message.";
    send(&mut j, &client, &id, cut).await;
    sent(&mut events, cut).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (now, behind) = ("Sent now, and read.", "Sent behind it.");
    send_steer(&mut j, &client, &id, now, "now-read").await;
    stub_delays(
        &sandbox,
        json!({ "failsUnread": true, "start": 400, "lateCancels": 300 }),
    );
    client
        .send_queued_now(id.clone())
        .await
        .expect("send_queued_now");
    send_steer(&mut j, &client, &id, behind, "behind-now").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    stub_delays(&sandbox, json!({ "lateCancels": 300 }));
    let heard_after = heard(&mut events, 7).await;
    stub_delays(&sandbox, json!({}));
    let waiting = stub_inbox(&sandbox, &opened);
    j.guard(
        "each is read or handed back, and OpenCode holds neither",
        heard_after
            == [
                "end: interrupted".to_string(),
                "reply".into(),
                "handed back".into(),
                "end: failed".into(),
                format!("sent: {now}"),
                "reply".into(),
                "end: completed".into(),
            ]
            && waiting == 0,
        json!({ "heard": heard_after, "leftWaiting": waiting }),
    );

    j.step("a waiting message taken back as its run fails is not read, and is read if OpenCode keeps it");
    let mut ends = Vec::new();
    for (how, refuses) in [("taken back", false), ("kept", true)] {
        stub_delays(
            &sandbox,
            json!({ "failsUnread": true, "start": 800,
                    "slowCancels": 1200, "refusesCancels": refuses }),
        );
        let (first, waits) = (format!("First, {how}."), format!("Waits, {how}."));
        send(&mut j, &client, &id, &first).await;
        sent(&mut events, &first).await;
        send_steer(&mut j, &client, &id, &waits, how).await;
        let (taken, ()) = tokio::join!(
            client.cancel_queued_message(id.clone(), how.to_string()),
            async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                stub_delays(&sandbox, json!({}));
            }
        );
        let heard = heard(&mut events, if refuses { 4 } else { 2 }).await;
        ends.push(
            json!({ "takenBack": taken.expect("cancel_queued_message"), "heard": heard,
                          "leftWaiting": stub_inbox(&sandbox, &opened) }),
        );
    }
    j.guard(
        "it is taken back or read, never both and never neither, and the message before it is read",
        ends == [
            json!({ "takenBack": true, "heard": ["reply", "end: completed"], "leftWaiting": 0 }),
            json!({ "takenBack": false, "leftWaiting": 0,
                    "heard": ["reply", "sent: Waits, kept.", "reply", "end: completed"] }),
        ],
        json!({ "runs": ends }),
    );

    j.step("an answer OpenCode calls settled is no warning, and a prompt it refuses is");
    let warned = |said: &str| {
        sandbox
            .server_log()
            .lines()
            .filter(|line| line.contains(" WARN ") && line.contains(said))
            .count()
    };
    stub_delays(&sandbox, json!({ "question": true }));
    send(&mut j, &client, &id, "Ask, and be answered twice.").await;
    let request = open_ask(&mut events).await.unwrap_or_default();
    refuse(&client, &id, "question", &request).await;
    turn_status(&mut events).await;
    refuse(&client, &id, "question", &request).await;
    answer(&client, &id, &request).await;
    stub_delays(&sandbox, json!({}));
    send(&mut j, &client, &id, "E2E_CONFLICT").await;
    let (_, refused) = turn(&mut events, "E2E_CONFLICT").await;
    let expected = ["inbox wake", "form reply", "form cancel"].map(warned);
    let real = warned("409 Conflict");
    j.guard(
        "only the refused prompt is logged as a warning",
        expected == [0, 0, 0]
            && real == 1
            && refused.is_some_and(|said| said.starts_with("⚠ OpenCode request failed")),
        json!({ "expectedConflicts": expected, "realConflicts": real }),
    );

    j.step("an ask OpenCode raises as the stop lands closes with the stopped turn");
    stub_delays(&sandbox, json!({ "reply": 2000, "lateAsk": true }));
    let late = "A turn stopped as it asks.";
    send(&mut j, &client, &id, late).await;
    sent(&mut events, late).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let stopped = turn_status(&mut events).await;
    let left_open = open_asks(&client, &id).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the turn ends interrupted, with no ask left open",
        stopped.as_deref() == Some("interrupted") && left_open.is_empty(),
        json!({ "turnStatus": stopped, "openAsks": left_open.len() }),
    );

    cut_or_join(&mut j, &client, &id, &mut events, "opencode").await;

    j.step("a turn cut while it writes keeps its thinking above the reply it led to");
    let (half, whole) = ("Reading the README.", "Reading the README. It says demo.");
    for (how, cut, reply, status) in [
        ("finishes", None, whole, "completed"),
        ("is stopped", None, half, "interrupted"),
        ("is cut by a send now", None, half, "interrupted"),
        (
            "is stopped after a gap as it writes",
            Some("session.text.delta"),
            half,
            "interrupted",
        ),
        (
            "is stopped, and the end of its thinking is lost",
            Some("session.reasoning.ended"),
            half,
            "interrupted",
        ),
    ] {
        let mid_text = if status == "completed" { 0 } else { 5000 };
        stub_delays(
            &sandbox,
            json!({ "thinks": true, "midText": mid_text, "cut": cut }),
        );
        let asked = format!("Think, then write, in a turn that {how}.");
        send(&mut j, &client, &id, &asked).await;
        if status == "interrupted" {
            match cut {
                Some("session.text.delta") => tokio::time::sleep(Duration::from_millis(1500)).await,
                _ => {
                    wait_for(&mut events, is_writing).await;
                }
            }
            stub_delays(&sandbox, json!({}));
            if how.contains("send now") {
                send_now(&mut j, &client, &id, "Answer this instead.", "past-thought").await;
            } else {
                client
                    .interrupt_session(id.clone())
                    .await
                    .expect("interrupt_session");
            }
        }
        let ended = turn_status(&mut events).await;
        let logged = parts_after(&client, &id, &asked).await;
        if how.contains("send now") {
            turn_status(&mut events).await;
        }
        j.guard(
            &format!("when the turn {how}, the log has the thinking, then the reply, once each"),
            ended.as_deref() == Some(status)
                && logged
                    == [
                        "thinking: STUB_THOUGHT".to_string(),
                        format!("reply: {reply}"),
                    ],
            json!({ "turnStatus": ended, "logged": logged }),
        );
    }
    stub_delays(&sandbox, json!({}));

    j.step("what the event stream lost while it reconnected is read back from OpenCode");
    stub_delays(&sandbox, json!({ "ask": true, "cut": "permission.asked" }));
    send(&mut j, &client, &id, "Run a command whose ask is lost.").await;
    let lost_ask = permission_ask(&mut events).await;
    if let Some(request_id) = &lost_ask {
        client
            .respond_permission(id.clone(), request_id.clone(), true, None)
            .await
            .expect("respond_permission");
    }
    let allowed = turn_status(&mut events).await;
    stub_delays(&sandbox, json!({ "cut": "session.inbox.delivered" }));
    let unseen = "A turn whose every event is lost.";
    send(&mut j, &client, &id, unseen).await;
    let (seen, replied) = turn(&mut events, unseen).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the lost ask shows and its turn completes, and a turn with no event seen shows its reply and ends",
        lost_ask.is_some()
            && allowed.as_deref() == Some("completed")
            && replied.is_some()
            && status_of(&seen).as_deref() == Some("completed"),
        json!({
            "askShown": lost_ask.is_some(),
            "askTurnStatus": allowed,
            "replied": replied.is_some(),
            "turnStatus": status_of(&seen),
        }),
    );

    j.step("a /command whose place in OpenCode's inbox a gap took runs once, in its own turn");
    for (answer, start) in [(0, 0), (0, 800), (1200, 0), (1200, 1500)] {
        stub_delays(
            &sandbox,
            json!({ "cutCommand": true, "commandAnswer": answer, "start": start }),
        );
        let command = "/stub-hello alone";
        send(&mut j, &client, &id, command).await;
        let heard = heard(&mut events, 3).await;
        j.guard(
            &format!("answered after {answer} ms and read after {start} ms, it ends its turn"),
            heard == [&format!("sent: {command}"), "reply", "end: completed"],
            json!({ "heard": heard }),
        );
    }
    for answer in [0, 1200] {
        stub_delays(&sandbox, json!({ "reply": 1800 }));
        let running = "A turn a command joins.";
        send(&mut j, &client, &id, running).await;
        sent(&mut events, running).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        stub_delays(
            &sandbox,
            json!({ "cutCommand": true, "commandAnswer": answer }),
        );
        let command = "/stub-hello mid-turn";
        let cmid = format!("command-in-gap-{answer}");
        send_steer(&mut j, &client, &id, command, &cmid).await;
        let heard = heard(&mut events, 4).await;
        j.guard(
            &format!("sent mid-turn and answered after {answer} ms, it is read once"),
            heard
                == [
                    "reply",
                    &format!("sent: {command}"),
                    "reply",
                    "end: completed",
                ],
            json!({ "heard": heard }),
        );
    }
    for (cut, sent_at_once) in [(true, false), (true, true), (false, false)] {
        stub_delays(&sandbox, json!({ "reply": 3000 }));
        let running = "A turn stopped with a command waiting.";
        send(&mut j, &client, &id, running).await;
        sent(&mut events, running).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        stub_delays(&sandbox, json!({ "cutCommand": cut }));
        let command = "/stub-hello never";
        let cmid = format!("command-stopped-{cut}-{sent_at_once}");
        send_steer(&mut j, &client, &id, command, &cmid).await;
        client
            .interrupt_session(id.clone())
            .await
            .expect("interrupt_session");
        let after = "What did you run?";
        let next = format!("after-{cmid}");
        if sent_at_once {
            send_steer(&mut j, &client, &id, after, &next).await;
        }
        let back = hand_back(&mut events, &cmid).await;
        stub_delays(&sandbox, json!({}));
        if !sent_at_once {
            send_steer(&mut j, &client, &id, after, &next).await;
        }
        let (_, reply) = turn(&mut events, after).await;
        let ran = reply
            .as_deref()
            .is_none_or(|r| r.contains("stub-hello never"));
        j.guard(
            match (cut, sent_at_once) {
                (true, false) => {
                    "a stop hands back the command the gap took, and OpenCode never runs it"
                }
                (true, true) => "nor does it with a message sent before the gap ends",
                (false, _) => "a stop hands back a command, and OpenCode never runs it",
            },
            back.cancelled_before_end && !back.echoed && !ran,
            json!({ "cancelledBeforeEnd": back.cancelled_before_end, "echoed": back.echoed,
                    "turnStatus": back.status, "ran": ran }),
        );
    }

    j.step(
        "a read-back that straddles the end of a run, or the delivery of a steer, loses neither",
    );
    stub_delays(
        &sandbox,
        json!({ "reply": 1500, "cut": "session.step.started", "activeWaitsForEnd": true }),
    );
    let ending = "A turn that ends while it is read back.";
    send(&mut j, &client, &id, ending).await;
    let (seen, replied) = turn(&mut events, ending).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1500)).await;
    let working = client
        .resume_session_attach(id.clone(), None, None, None, Some(LogCursor::Empty))
        .await
        .expect("resume_session")
        .turn_started_at
        .is_some();
    j.guard(
        "the turn ends once, completed, with its reply, and leaves nothing working",
        recalls(&replied)
            && status_of(&seen).as_deref() == Some("completed")
            && extra == 0
            && !working,
        json!({ "replied": replied.is_some(), "turnStatus": status_of(&seen),
                "laterTurnEnds": extra, "working": working }),
    );
    stub_delays(
        &sandbox,
        json!({ "reply": 1500, "cut": "session.step.started", "inboxWaitsForDelivery": true }),
    );
    let running = "A turn whose steer is read as it is read back.";
    send(&mut j, &client, &id, running).await;
    sent(&mut events, running).await;
    let steer = "Steered in during the gap.";
    send_steer(&mut j, &client, &id, steer, "steer-in-gap").await;
    let steered = steered_turn(&mut events, steer).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the steer is echoed after the first reply and answered, and the turn ends once",
        steered.echo_after_reply && steered.replied && steered.turn_ends == 1,
        json!({ "echoAfterFirstReply": steered.echo_after_reply, "steerReplied": steered.replied,
                "turnEnds": steered.turn_ends }),
    );

    stub_delays(
        &sandbox,
        json!({ "fail": "model gone", "cut": "session.execution.failed" }),
    );
    let failing = "Fail, and lose the end.";
    send(&mut j, &client, &id, failing).await;
    let (seen, said) = turn(&mut events, failing).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1500)).await;
    j.guard(
        "a failure read back ends the turn once, with its own error",
        status_of(&seen).as_deref() == Some("failed")
            && said.as_deref() == Some("⚠ OpenCode error: model gone")
            && extra == 0,
        json!({ "said": said, "turnStatus": status_of(&seen), "laterTurnEnds": extra }),
    );
    stub_delays(&sandbox, json!({ "agent": "plan" }));
    let planned = "Answer as the plan agent.";
    send(&mut j, &client, &id, planned).await;
    turn(&mut events, planned).await;
    stub_delays(&sandbox, json!({ "idleCut": true }));
    let built = "Answer as the build agent, then lose the stream.";
    send(&mut j, &client, &id, built).await;
    let (seen, _) = turn(&mut events, built).await;
    let extra = turn_ends(&mut events, Duration::from_millis(2000)).await;
    j.guard(
        "a gap after the last turn ended adds no end",
        status_of(&seen).as_deref() == Some("completed") && extra == 0,
        json!({ "turnStatus": status_of(&seen), "laterTurnEnds": extra }),
    );
    stub_delays(
        &sandbox,
        json!({ "partial": true, "midText": 1500, "cut": "session.text.delta" }),
    );
    let halfway = "Answer across a gap.";
    send(&mut j, &client, &id, halfway).await;
    let (seen, whole) = turn(&mut events, halfway).await;
    let replies = seen
        .iter()
        .filter(|e| matches!(e, SessionEvent::AssistantText { .. }))
        .count();
    j.guard(
        "a reply caught half-written shows once, whole",
        recalls(&whole) && replies == 1 && status_of(&seen).as_deref() == Some("completed"),
        json!({ "replied": recalls(&whole), "replies": replies, "turnStatus": status_of(&seen) }),
    );
    for (cut, during) in [
        ("session.tool.input.started", "its call's input is written"),
        ("session.text.ended", "it closes, its call just made"),
    ] {
        stub_delays(
            &sandbox,
            json!({ "callMidText": true, "midText": 1500, "cut": cut }),
        );
        let announced = format!("Announce a call, across a gap as {during}.");
        send(&mut j, &client, &id, &announced).await;
        let (seen, _) = turn(&mut events, &announced).await;
        let said: Vec<&str> = seen
            .iter()
            .filter_map(|e| match e {
                SessionEvent::AssistantText { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let calls = seen
            .iter()
            .filter(|e| matches!(e, SessionEvent::ToolUse { .. }))
            .count();
        j.guard(
            &format!("a text cut by a gap as {during} is logged whole, and no part of it twice"),
            said.concat() == "Reading the README. It says demo."
                && calls == 1
                && status_of(&seen).as_deref() == Some("completed"),
            json!({ "said": said, "calls": calls, "turnStatus": status_of(&seen) }),
        );
    }
    stub_delays(
        &sandbox,
        json!({ "deaf": true, "cut": "session.execution.succeeded" }),
    );
    let outage = "Answer, then lose the end while no read is answered.";
    send(&mut j, &client, &id, outage).await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    stub_delays(&sandbox, json!({}));
    let (seen, reply) = turn(&mut events, outage).await;
    j.guard(
        "a gap OpenCode cannot answer for yet is read back once it can",
        recalls(&reply) && status_of(&seen).as_deref() == Some("completed"),
        json!({ "replied": recalls(&reply), "turnStatus": status_of(&seen) }),
    );
    stub_delays(
        &sandbox,
        json!({ "ask": true, "child": true, "childGone": true, "cut": "session.execution.succeeded" }),
    );
    let orphaned = "Have a subagent ask, delete its session, then lose the end.";
    send(&mut j, &client, &id, orphaned).await;
    let asked = permission_ask(&mut events).await.expect("an ask");
    allow(&client, &id, &asked).await;
    let ended = turn_status(&mut events).await;
    j.guard(
        "a gap after a subagent's session is deleted still ends the turn",
        ended.as_deref() == Some("completed"),
        json!({ "turnStatus": ended }),
    );
    stub_delays(&sandbox, json!({ "ask": true, "loseAnswer": true }));
    let unsent = "Ask, and lose the answer.";
    send(&mut j, &client, &id, unsent).await;
    let first = permission_ask(&mut events).await.expect("an ask");
    allow(&client, &id, &first).await;
    let again = permission_ask(&mut events).await;
    if let Some(again) = &again {
        allow(&client, &id, again).await;
    }
    let status = turn_status(&mut events).await;
    j.guard(
        "an ask whose answer never arrived shows again, and answering it finishes the turn",
        again.as_ref() == Some(&first) && status.as_deref() == Some("completed"),
        json!({ "shownAgain": again == Some(first), "turnStatus": status }),
    );
    stub_delays(
        &sandbox,
        json!({ "ask": true, "busy": true, "cut": "permission.asked" }),
    );
    let busy = "Ask while the session never rests.";
    send(&mut j, &client, &id, busy).await;
    let ask = permission_ask(&mut events).await;
    if let Some(ask) = &ask {
        allow(&client, &id, ask).await;
    }
    let status = turn_status(&mut events).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1000)).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "a session too busy to read at rest is read back all the same",
        ask.is_some() && status.as_deref() == Some("completed") && extra == 0,
        json!({ "askShown": ask.is_some(), "turnStatus": status, "laterTurnEnds": extra }),
    );

    j.step("a stop OpenCode gets before its prompt starts, or ahead of a newer prompt, stops only its own turn");
    stub_delays(&sandbox, json!({ "start": 1000, "reply": 2000 }));
    let early = "A turn stopped before OpenCode starts it.";
    send(&mut j, &client, &id, early).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let (seen, stopped_reply) = turn(&mut events, early).await;
    let late_replies = replies_within(&mut events, Duration::from_secs(4)).await;
    stub_delays(&sandbox, json!({ "abortDelay": 1000, "reply": 2000 }));
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    let after = "A turn sent right after a stop.";
    send(&mut j, &client, &id, after).await;
    let (after_seen, after_reply) = turn(&mut events, after).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "the early stop ends its turn with no reply after it, and a turn sent after a stop gets its reply",
        status_of(&seen).as_deref() == Some("interrupted")
            && stopped_reply.is_none()
            && late_replies == 0
            && after_reply.is_some()
            && status_of(&after_seen).as_deref() == Some("completed"),
        json!({
            "stoppedStatus": status_of(&seen),
            "stoppedReplied": stopped_reply.is_some(),
            "repliesAfterTheStop": late_replies,
            "afterReplied": after_reply.is_some(),
            "afterStatus": status_of(&after_seen),
        }),
    );

    j.step("a turn that fails before any reply ends once, as failed");
    stub_delays(&sandbox, json!({ "fail": "model gone" }));
    let failing = "Fail before replying.";
    send(&mut j, &client, &id, failing).await;
    let (seen, said) = turn(&mut events, failing).await;
    let extra = turn_ends(&mut events, Duration::from_millis(1500)).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "it ends once as failed, and the transcript says why",
        status_of(&seen).as_deref() == Some("failed")
            && said.as_deref() == Some("⚠ OpenCode error: model gone")
            && extra == 0,
        json!({ "said": said, "turnStatus": status_of(&seen), "laterTurnEnds": extra }),
    );

    j.step("a reply the server is killed in is in the chat once, though OpenCode has it too");
    stub_delays(&sandbox, json!({ "partial": true, "midText": 30000 }));
    let cut = "A reply the server dies in.";
    send(&mut j, &client, &id, cut).await;
    sent(&mut events, cut).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    drop(events);
    let crashed = server.crash().await;
    stub_delays(&sandbox, json!({}));
    let server = Server::start(&sandbox).await;
    let client = server.client();
    j.call(
        &client,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    let woken = |text: &str| text.contains("hyprlayer restarted at");
    let deadline = Instant::now() + IO;
    while replies_to(&client, &id, woken).await.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let events = resume(&client, &id).await;
    let kept = replies_to(&client, &id, |text| text == cut).await;
    let after = replies_to(&client, &id, woken).await;
    j.guard(
        "the chat has what it had received, then the wake's own reply",
        crashed && kept == ["model="] && matches!(&after[..], [reply] if reply.contains(cut)),
        json!({ "kept": kept, "repliesToTheWake": after.len() }),
    );

    j.step("a resume after OpenCode's data is wiped starts a new session and says so");
    drop(events);
    let stopped = server.shutdown(&client).await;
    std::fs::remove_dir_all(sandbox.app_data.join("opencode")).expect("wipe OpenCode's data");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut events = resume(&client, &id).await;
    let lost = "Do you still know the nonce?";
    send(&mut j, &client, &id, lost).await;
    let (seen, after_wipe) = turn(&mut events, lost).await;
    let replaced = harness_session(&mut j, &client, &ws, &id).await;
    let notice = notices(&seen);
    j.guard(
        "the turn runs in a new OpenCode session, and the transcript says the context is gone",
        stopped.status.success()
            && replaced != opened
            && replaced.starts_with("ses_")
            && after_wipe.is_some()
            && !recalls(&after_wipe)
            && notice.len() == 1,
        json!({ "reply": after_wipe, "replacedSession": replaced != opened, "notice": notice }),
    );

    j.step(
        "a retried start that never got an OpenCode session creates one, and a restart reuses it",
    );
    drop(events);
    let (retried, prompt, _stream_id, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "Start on a model OpenCode lacks.".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-missing-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let retried = retried.id;
    j.alias(&retried, "$RETRIED");
    let launched = j
        .call(
            &client,
            Request::LaunchAndConverse {
                session_id: retried.clone(),
            },
        )
        .await;
    let exited = turn_ends_or_exit(&mut events).await;
    let before = harness_session(&mut j, &client, &ws, &retried).await;
    j.call(
        &client,
        Request::SetSessionModel {
            session_id: retried.clone(),
            model: Some("opencode/stub-free".into()),
        },
    )
    .await
    .expect("set_session_model");
    drop(events);
    let mut events = resume(&client, &retried).await;
    let (_, replayed) = turn(&mut events, &prompt).await;
    let created = harness_session(&mut j, &client, &ws, &retried).await;
    j.guard(
        "the retry replays the stored prompt into a new OpenCode session",
        launched.is_err()
            && exited
            && before.is_empty()
            && created.starts_with("ses_")
            && replayed.as_deref() == Some("model=stub-free earlier=[]"),
        json!({
            "launchFailed": launched.is_err(),
            "exited": exited,
            "sessionBefore": before,
            "sessionAfter": created.starts_with("ses_"),
            "reply": replayed,
        }),
    );
    j.alias(&created, "$RETRIED_SESSION");
    drop(events);
    let mut events = restart(&client, &retried).await;
    let still = "Still there?";
    send(&mut j, &client, &retried, still).await;
    let (_, kept) = turn(&mut events, still).await;
    let reused = harness_session(&mut j, &client, &ws, &retried).await;
    j.guard(
        "a restart continues that OpenCode session",
        reused == created
            && kept
                .as_deref()
                .is_some_and(|r| r.ends_with(&format!("earlier=[{prompt}]"))),
        json!({ "harnessSession": reused, "reply": kept }),
    );

    j.step("when opencode serve dies mid-turn, each session on it ends, and a resume continues");
    stub_delays(&sandbox, json!({ "reply": 30000 }));
    let stranded = "A turn the server dies in.";
    send(&mut j, &client, &retried, stranded).await;
    sent(&mut events, stranded).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let deadline = kill_serve(&sandbox) + Duration::from_secs(5);
    let exited = exit_by(&mut events, deadline).await;
    let rows = crashed_by(&client, &ws, [&id, &retried], deadline).await;
    stub_delays(&sandbox, json!({}));
    j.guard(
        "within 5s both sessions on it end as crashed, and neither reads as working",
        exited == Some(ExitOutcome::Crashed)
            && rows == [json!(["crashed", false]), json!(["crashed", false])],
        json!({ "exited": exited, "sessions": rows }),
    );
    drop(events);
    let mut events = resume(&client, &retried).await;
    let back = "Back after the crash?";
    send(&mut j, &client, &retried, back).await;
    let (_, after_crash) = turn(&mut events, back).await;
    let continued = harness_session(&mut j, &client, &ws, &retried).await;
    j.guard(
        "the resume starts a new server and continues the same OpenCode session",
        continued == created
            && after_crash
                .as_deref()
                .is_some_and(|r| r.ends_with(&format!("{still} | {stranded}]"))),
        json!({ "harnessSession": continued, "reply": after_crash }),
    );

    j.step("a provider key added mid-session reaches the session's next turn, not the running one");
    stub_delays(&sandbox, json!({ "reply": 1500 }));
    let running = "A turn running as the key lands.";
    send(&mut j, &client, &retried, running).await;
    sent(&mut events, running).await;
    let replaced = serve_port(&sandbox);
    j.call(
        &client,
        Request::OpencodeSetProviderKey {
            provider: "openai".into(),
            key: "sk-e2e-not-a-real-key".into(),
        },
    )
    .await
    .expect("opencode_set_provider_key");
    let kept_running = turn_status(&mut events).await;
    stub_delays(&sandbox, json!({}));
    j.call(
        &client,
        Request::SetSessionModel {
            session_id: retried.clone(),
            model: Some("openai/stub-keyed".into()),
        },
    )
    .await
    .expect("set_session_model");
    let keyed = "First turn with the new key.";
    send(&mut j, &client, &retried, keyed).await;
    let (seen, reply) = turn(&mut events, keyed).await;
    let moved = harness_session(&mut j, &client, &ws, &retried).await;
    let reload_notice = |e: &SessionEvent| {
        serde_json::to_value(e)
            .is_ok_and(|v| v["kind"] == "relaunched" && v["reason"] == "providerSettings")
    };
    let notice = seen.iter().any(reload_notice);
    let stored_notices = client
        .get_session_log(retried.clone())
        .await
        .expect("get_session_log")
        .iter()
        .filter(|row| reload_notice(&row.event))
        .count();
    let released = eventually(Duration::from_secs(5), || {
        std::net::TcpStream::connect(("127.0.0.1", replaced)).is_err()
    })
    .await;
    j.guard(
        "the turn running as the key lands ends completed",
        kept_running.as_deref() == Some("completed"),
        json!({ "turnStatus": kept_running }),
    );
    j.guard(
        "the next turn says it reloads, then runs on the keyed model in the same OpenCode session",
        notice
            && model_of(&reply) == Some("stub-keyed")
            && status_of(&seen).as_deref() == Some("completed")
            && moved == created,
        json!({
            "reloadNotice": notice,
            "reply": reply,
            "turnStatus": status_of(&seen),
            "harnessSession": moved,
        }),
    );
    j.guard(
        "the notice is live only: a stored one would read as an exit that dropped the turn",
        stored_notices == 0,
        json!({ "storedNotices": stored_notices }),
    );
    j.guard(
        "the replaced opencode serve exits once no session runs on it",
        released,
        json!({ "released": released }),
    );

    j.step("a provider signs in through hyprlayer's OpenCode server and its models run");
    let methods = client
        .opencode_sign_in_methods()
        .await
        .expect("opencode_sign_in_methods");
    let offered = methods
        .iter()
        .any(|m| m.provider == "stubauth" && m.method_id == "device");
    let attempt = client
        .opencode_begin_sign_in("stubauth".into(), "device".into())
        .await
        .expect("opencode_begin_sign_in");
    let mut status = None;
    for _ in 0..5 {
        let read = client
            .opencode_sign_in_status("stubauth".into(), attempt.attempt_id.clone())
            .await
            .expect("opencode_sign_in_status");
        let done = read != hyprlayer_core::opencode::config::OpencodeSignInStatus::Pending;
        status = Some(read);
        if done {
            break;
        }
    }
    let listed = client
        .opencode_auth_list()
        .await
        .expect("opencode_auth_list");
    let signed_in = listed
        .iter()
        .any(|e| e.provider == "stubauth" && e.kind == "signIn" && e.remedy.is_none());
    j.call(
        &client,
        Request::SetSessionModel {
            session_id: retried.clone(),
            model: Some("stubauth/stub-keyed".into()),
        },
    )
    .await
    .expect("set_session_model");
    drop(events);
    let mut events = resume(&client, &retried).await;
    let signed = "First turn on the signed-in provider.";
    send(&mut j, &client, &retried, signed).await;
    let (seen, reply) = turn(&mut events, signed).await;
    let after_remove = client
        .opencode_remove_provider("stubauth".into())
        .await
        .expect("opencode_remove_provider");
    j.guard(
        "the sign-in completes, the provider lists as signed in, and a turn runs on its model",
        offered
            && status == Some(hyprlayer_core::opencode::config::OpencodeSignInStatus::Complete)
            && attempt.instructions == "Enter code: STUB-CODE"
            && signed_in
            && model_of(&reply) == Some("stub-keyed")
            && status_of(&seen).as_deref() == Some("completed"),
        json!({ "offered": offered, "status": status, "signedIn": signed_in, "reply": reply,
                "turnStatus": status_of(&seen) }),
    );
    j.guard(
        "removing it drops the sign-in",
        !after_remove.iter().any(|e| e.provider == "stubauth"),
        json!({ "listed": after_remove.iter().map(|e| e.provider.clone()).collect::<Vec<_>>() }),
    );

    j.step("cancelling a sign-in closes its attempt on the OpenCode server");
    let cancelled = client
        .opencode_begin_sign_in("stubauth".into(), "device".into())
        .await
        .expect("opencode_begin_sign_in");
    client
        .opencode_cancel_sign_in("stubauth".into(), cancelled.attempt_id.clone())
        .await
        .expect("opencode_cancel_sign_in");
    let after_cancel = client
        .opencode_sign_in_status("stubauth".into(), cancelled.attempt_id.clone())
        .await;
    let listed = client
        .opencode_auth_list()
        .await
        .expect("opencode_auth_list");
    j.guard(
        "the cancelled attempt is gone and the provider is not signed in",
        after_cancel.is_err() && !listed.iter().any(|e| e.provider == "stubauth"),
        json!({ "statusAfterCancel": after_cancel.as_ref().map_or("not found", |_| "still open"),
                "listed": listed.iter().map(|e| e.provider.clone()).collect::<Vec<_>>() }),
    );

    j.step("a server whose event stream never opens, or that exits first, fails the launch and says why");
    let deadline = kill_serve(&sandbox) + Duration::from_secs(5);
    exit_by(&mut events, deadline).await;
    drop(events);
    let mut failures = Vec::new();
    for events in ["exit", "never"] {
        stub_delays(&sandbox, json!({ "events": events }));
        let (unopened, _, _, _unopened_events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                format!("Start with an event stream that answers {events}."),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Opencode),
                    model: Some("opencode/stub-free".into()),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.alias(&unopened.id, format!("$UNOPENED_{events}"));
        let failed = j
            .call(
                &client,
                Request::LaunchAndConverse {
                    session_id: unopened.id,
                },
            )
            .await
            .err();
        failures.push(failed.map(|e| e.message).unwrap_or_default());
    }
    stub_delays(&sandbox, json!({}));
    j.guard(
        "each launch fails with its own reason",
        failures[0].contains("exited during startup")
            && failures[0].contains("the stub gives up")
            && failures[1].contains("did not open its event stream in time"),
        json!({ "exit": failures[0].contains("the stub gives up"), "never": failures[1] }),
    );

    j.step("an OpenCode 1 binary is refused before it runs, with how to fix it");
    sandbox.stage_tool("opencode", "#!/bin/sh\necho 1.19.6\n");
    let statuses = client.redetect_binaries().await.expect("redetect_binaries");
    let opencode = statuses
        .iter()
        .find(|s| s.kind == hyprlayer_core::process::binaries::BinaryKind::OpenCode)
        .map(|s| serde_json::to_value(&s.state).unwrap_or_default());
    let (gated, _, _, _gated_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "Start on OpenCode 1.".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&gated.id, "$GATED");
    // Checked at every launch, before the running server is reused or a new one starts.
    let refused = j
        .call(
            &client,
            Request::LaunchAndConverse {
                session_id: gated.id.clone(),
            },
        )
        .await
        .err()
        .map(|e| json!({ "code": e.code, "remedy": e.remedy }));
    j.guard(
        "the binary reads unsupported and a launch fails with the remedy",
        opencode == Some(json!({ "state": "tooOld", "min": "2.4.0" }))
            && refused
                == Some(json!({ "code": "opencode_unsupported", "remedy": "Install @opencode/cli 2.4 or later." })),
        json!({ "binary": opencode, "refused": refused }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );

    j.finish();
}

async fn replies_to(client: &RpcClient, id: &str, asked: impl Fn(&str) -> bool) -> Vec<String> {
    let log = client.get_session_log(id.to_string()).await;
    (log.expect("get_session_log").into_iter())
        .map(|row| row.event)
        .skip_while(|e| !matches!(e, SessionEvent::UserMessage { text, .. } if asked(text)))
        .skip(1)
        .take_while(|e| !matches!(e, SessionEvent::UserMessage { .. }))
        .filter_map(|e| match e {
            SessionEvent::AssistantText { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

async fn parts_after(client: &RpcClient, id: &str, asked: &str) -> Vec<String> {
    client
        .get_session_log(id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|row| row.event)
        .skip_while(|e| !matches!(e, SessionEvent::UserMessage { text, .. } if text == asked))
        .take_while(|e| !matches!(e, SessionEvent::TurnDone { .. }))
        .filter_map(|e| match e {
            SessionEvent::Thinking { text, .. } => Some(format!("thinking: {text}")),
            SessionEvent::AssistantText { text, .. } => Some(format!("reply: {text}")),
            _ => None,
        })
        .collect()
}

fn recalls(reply: &Option<String>) -> bool {
    reply.as_deref().is_some_and(|r| r.contains(NONCE))
}

fn model_of(reply: &Option<String>) -> Option<&str> {
    reply.as_deref()?.strip_prefix("model=")?.split(' ').next()
}

fn stub_delays(sandbox: &Sandbox, delays: serde_json::Value) {
    let control = sandbox.app_data.join("opencode/opencode-stub/control.json");
    std::fs::write(control, delays.to_string()).expect("write the stub's delays");
}

/// An in-place relaunch on the model the session already runs.
async fn restart(client: &RpcClient, id: &str) -> EventStream<SessionEvent> {
    let (_, _, _, events) = client
        .restart_session_stream(
            id.to_string(),
            Some("opencode/stub-other-free".into()),
            None,
            None,
        )
        .await
        .expect("restart_session");
    events
}

async fn resume(client: &RpcClient, id: &str) -> EventStream<SessionEvent> {
    let (_, _, _, events) = client
        .resume_session_stream(id.to_string(), None, None, None, None)
        .await
        .expect("resume_session");
    events
}

async fn send(j: &mut Journey, client: &RpcClient, id: &str, text: &str) {
    j.call(
        client,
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

async fn stop_with_job(
    j: &mut Journey,
    client: &RpcClient,
    sandbox: &Sandbox,
    id: &str,
    events: &mut EventStream<SessionEvent>,
    delays: serde_json::Value,
) {
    let stub = sandbox.app_data.join("opencode/opencode-stub");
    std::fs::remove_file(stub.join("job-release")).expect("a new background command");
    stub_delays(sandbox, delays);
    let text = "A turn stopped with a command running.";
    send(j, client, id, text).await;
    sent(events, text).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .interrupt_session(id.to_string())
        .await
        .expect("interrupt_session");
    turn_status(events).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// A send that carries a client message id, as the composer's steer does.
async fn send_steer(j: &mut Journey, client: &RpcClient, id: &str, text: &str, cmid: &str) {
    j.call(
        client,
        Request::SendUserMessage {
            session_id: id.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: Some(cmid.into()),
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
}

async fn allow(client: &RpcClient, id: &str, ask: &str) {
    client
        .respond_permission(id.to_string(), ask.to_string(), true, None)
        .await
        .expect("respond_permission");
}

struct Steered {
    echo_after_reply: bool,
    replied: bool,
    turn_ends: usize,
}

/// Reads a running turn into which `steer` was sent, until its end and a quiet second after.
async fn steered_turn(events: &mut EventStream<SessionEvent>, steer: &str) -> Steered {
    let mut out = Steered {
        echo_after_reply: false,
        replied: false,
        turn_ends: 0,
    };
    let (mut replies, mut echoed) = (0, false);
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            match &event {
                SessionEvent::AssistantText { .. } => {
                    replies += 1;
                    out.replied |= echoed;
                }
                SessionEvent::UserMessage { text, .. } if text == steer => {
                    echoed = true;
                    out.echo_after_reply = replies == 1;
                }
                SessionEvent::TurnDone { .. } => {
                    out.turn_ends += 1;
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    out.turn_ends += turn_ends(events, Duration::from_millis(1000)).await;
    out
}

struct HandBack {
    cancelled_before_end: bool,
    echoed: bool,
    status: Option<String>,
    cut_by: Option<CutBy>,
}

async fn hand_back(events: &mut EventStream<SessionEvent>, cmid: &str) -> HandBack {
    let mut out = HandBack {
        cancelled_before_end: false,
        echoed: false,
        status: None,
        cut_by: None,
    };
    let mut cancelled = false;
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::CommandLifecycle {
                    command_uuid,
                    state,
                    ..
                } if command_uuid == cmid && state == "cancelled" => {
                    cancelled = true;
                }
                SessionEvent::UserMessage {
                    client_message_id: Some(id),
                    ..
                } if id == cmid => out.echoed = true,
                SessionEvent::TurnDone {
                    turn_status,
                    cut_by,
                    ..
                } => {
                    out.cancelled_before_end = cancelled;
                    out.status = turn_status;
                    out.cut_by = cut_by;
                    return;
                }
                _ => {}
            }
        }
    })
    .await;
    out
}

/// The row's stored harness session id.
async fn harness_session(j: &mut Journey, client: &RpcClient, ws: &str, id: &str) -> String {
    let sessions = j
        .call(
            client,
            Request::ListSessions {
                workstream_id: ws.to_string(),
            },
        )
        .await
        .expect("list_sessions");
    sessions
        .as_array()
        .and_then(|all| all.iter().find(|s| s["id"] == id))
        .and_then(|s| s["claudeSessionId"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// Every event up to the end of the turn `sent` started, and its reply; a replayed log
/// carries earlier turns, so only the text after `sent`'s own user message counts.
async fn turn(
    events: &mut EventStream<SessionEvent>,
    sent: &str,
) -> (Vec<SessionEvent>, Option<String>) {
    let mut seen = Vec::new();
    let mut reply = None;
    let _ = tokio::time::timeout(IO, async {
        let mut started = false;
        while let Some(event) = events.recv().await {
            match &event {
                SessionEvent::UserMessage { text, .. } if text == sent => started = true,
                SessionEvent::AssistantText { text, .. } if started => reply = Some(text.clone()),
                SessionEvent::TurnDone { .. } if started => {
                    seen.push(event);
                    return;
                }
                _ => {}
            }
            seen.push(event);
        }
    })
    .await;
    (seen, reply)
}

/// Waits for the user message `text`, as the driver reports it on send.
async fn sent(events: &mut EventStream<SessionEvent>, text: &str) {
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if matches!(&event, SessionEvent::UserMessage { text: said, .. } if said == text) {
                return;
            }
        }
    })
    .await;
}

async fn replies_within(events: &mut EventStream<SessionEvent>, window: Duration) -> usize {
    let mut replies = 0;
    let _ = tokio::time::timeout(window, async {
        while let Some(event) = events.recv().await {
            replies += usize::from(matches!(event, SessionEvent::AssistantText { .. }));
        }
    })
    .await;
    replies
}

/// The turn ends that arrive within `window`, where a turn that ended once should see none.
async fn turn_ends(events: &mut EventStream<SessionEvent>, window: Duration) -> usize {
    let mut ends = 0;
    let _ = tokio::time::timeout(window, async {
        while let Some(event) = events.recv().await {
            ends += usize::from(matches!(event, SessionEvent::TurnDone { .. }));
        }
    })
    .await;
    ends
}

async fn turn_replies(events: &mut EventStream<SessionEvent>) -> Vec<String> {
    let mut replies = Vec::new();
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::AssistantText { text, .. } => replies.push(text),
                SessionEvent::TurnDone { .. } => return,
                _ => {}
            }
        }
    })
    .await;
    replies
}

async fn permission_ask(events: &mut EventStream<SessionEvent>) -> Option<String> {
    tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if let SessionEvent::PermissionAsk { request_id, .. } = event {
                return Some(request_id);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// The request id of the next ask, once the text after it has made it older than the newest row.
async fn ask_behind_aside(events: &mut EventStream<SessionEvent>) -> Option<String> {
    tokio::time::timeout(IO, async {
        let mut asked = None;
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::PermissionAsk { request_id, .. }
                | SessionEvent::QuestionAsk { request_id, .. } => asked = Some(request_id),
                SessionEvent::AssistantText { .. } if asked.is_some() => return asked,
                _ => {}
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// The request ids a one-row tail read carries as still open.
async fn open_asks(client: &RpcClient, id: &str) -> Vec<String> {
    let page = client
        .list_session_turns(id.to_string(), LogCursor::Tail, 1)
        .await
        .expect("list_session_turns");
    page.open_asks
        .iter()
        .filter_map(|ask| match &ask.event {
            SessionEvent::PermissionAsk { request_id, .. }
            | SessionEvent::QuestionAsk { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .collect()
}

async fn open_ask(events: &mut EventStream<SessionEvent>) -> Option<String> {
    tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if let SessionEvent::PermissionAsk { request_id, .. }
            | SessionEvent::QuestionAsk { request_id, .. } = event
            {
                return Some(request_id);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

async fn refuse(client: &RpcClient, id: &str, ask: &str, request: &str) {
    let (id, request) = (id.to_string(), request.to_string());
    match ask {
        "question" => {
            client
                .answer_question(id, request, QuestionAnswers(BTreeMap::new()))
                .await
        }
        _ => client.respond_permission(id, request, false, None).await,
    }
    .expect("refuse the ask");
}

async fn answer(client: &RpcClient, id: &str, request: &str) {
    let answers = BTreeMap::from([("Proceed?".to_string(), "Yes".to_string())]);
    client
        .answer_question(
            id.to_string(),
            request.to_string(),
            QuestionAnswers(answers),
        )
        .await
        .expect("answer_question");
}

fn stub_inbox(sandbox: &Sandbox, session: &str) -> usize {
    let stored = (sandbox.app_data)
        .join("opencode/opencode-stub/sessions")
        .join(format!("{session}.json"));
    sandbox.read_json(&stored)["inbox"]
        .as_array()
        .map_or(0, Vec::len)
}

async fn heard(events: &mut EventStream<SessionEvent>, count: usize) -> Vec<String> {
    let mut heard = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let quiet = Instant::now() + Duration::from_secs(1);
        let until = if heard.len() < count { deadline } else { quiet };
        let Ok(Some(event)) = tokio::time::timeout_at(until, events.recv()).await else {
            return heard;
        };
        heard.extend(match event {
            SessionEvent::UserMessage { text, .. } => Some(format!("sent: {text}")),
            SessionEvent::AssistantText { .. } => Some("reply".into()),
            SessionEvent::CommandLifecycle { state, .. } if state == "cancelled" => {
                Some("handed back".into())
            }
            SessionEvent::TurnDone { turn_status, .. } => {
                Some(format!("end: {}", turn_status.unwrap_or_default()))
            }
            _ => None,
        });
    }
}

async fn turn_status(events: &mut EventStream<SessionEvent>) -> Option<String> {
    tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if let SessionEvent::TurnDone { turn_status, .. } = event {
                return turn_status;
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

fn notices(seen: &[SessionEvent]) -> Vec<&str> {
    seen.iter()
        .filter_map(|e| match e {
            SessionEvent::ProtocolError { detail, .. } => Some(detail.as_str()),
            _ => None,
        })
        .collect()
}

fn status_of(seen: &[SessionEvent]) -> Option<String> {
    seen.iter().rev().find_map(|e| match e {
        SessionEvent::TurnDone { turn_status, .. } => turn_status.clone(),
        _ => None,
    })
}

fn kill_serve(sandbox: &Sandbox) -> Instant {
    let record = std::fs::read_to_string(sandbox.app_data.join("opencode-server.pid"))
        .expect("read the opencode serve pid");
    let pid = record.lines().next().unwrap_or_default();
    let port = serve_port(sandbox);
    // WHY: on Windows the pid is the `.exe` shim's, so the tree goes too, the stub under sh included.
    let status = match cfg!(windows) {
        true => std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", pid])
            .status(),
        false => std::process::Command::new("kill")
            .args(["-9", pid])
            .status(),
    }
    .expect("run the kill");
    let killed_at = Instant::now();
    // WHY: a shim exits by itself once its child is killed, and taskkill then fails on the missing pid.
    assert!(
        status.success() || cfg!(windows),
        "kill opencode serve {pid}"
    );
    let gone_by = killed_at + Duration::from_secs(2);
    while serve_listens(port) {
        assert!(
            Instant::now() < gone_by,
            "opencode serve {pid} still listens on {port} after the kill ({status})"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    killed_at
}

fn serve_listens(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    // WHY: Windows retries a refused loopback connect for about 2 s; a live listener answers at once.
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok()
}

fn serve_port(sandbox: &Sandbox) -> u16 {
    let record = std::fs::read_to_string(sandbox.app_data.join("opencode-server.pid"))
        .expect("read the opencode serve record");
    record
        .split_whitespace()
        .last()
        .and_then(|port| port.parse().ok())
        .expect("the record ends with the port")
}

async fn exit_by(events: &mut EventStream<SessionEvent>, deadline: Instant) -> Option<ExitOutcome> {
    tokio::time::timeout_at(deadline, async {
        while let Some(event) = events.recv().await {
            if let SessionEvent::Exited { outcome, .. } = event {
                return Some(outcome);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

async fn crashed_by(
    client: &RpcClient,
    ws: &str,
    ids: [&str; 2],
    deadline: Instant,
) -> Vec<serde_json::Value> {
    loop {
        let sessions = client
            .list_sessions(ws.to_string())
            .await
            .expect("list_sessions");
        let rows: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| match sessions.iter().find(|s| s.id == *id) {
                Some(s) => json!([s.state, s.working]),
                None => json!(null),
            })
            .collect();
        if rows.iter().all(|row| row[0] == "crashed") || Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the session's harness exited, as a start that failed before it launched does.
async fn turn_ends_or_exit(events: &mut EventStream<SessionEvent>) -> bool {
    tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::Exited { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}
