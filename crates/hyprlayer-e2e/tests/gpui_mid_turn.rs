use std::sync::atomic::Ordering;
use std::time::Duration;

use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, codex_lead_stub, json, text};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const PAST_THE_STOP_CHECK: Duration = Duration::from_secs(5);

fn queued(d: &Value) -> Vec<String> {
    d["session"]["queued"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| text(m, "/text"))
        .collect()
}

fn last_kind(d: &Value) -> Option<&str> {
    d["session"]["kinds"].as_array()?.last()?.as_str()
}

fn idle(d: &Value) -> bool {
    d["session"]["link"] == "attached" && d["session"]["streaming"] == false
}

fn brief(d: &Value) -> Value {
    let s = &d["session"];
    json!({
        "state": s["state"],
        "link": s["link"],
        "streaming": s["streaming"],
        "kinds": s["kinds"],
        "queued": queued(d),
        "composer": s["composer"]["text"],
    })
}

fn turns_opened(sandbox: &Sandbox, session: &str) -> Vec<String> {
    std::fs::read_to_string(
        sandbox
            .root
            .join("agent-control")
            .join(session)
            .join("requests.log"),
    )
    .expect("codex's requests")
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter(|request| request["method"] == "turn/start")
    .map(|request| text(&request, "/params/input/0/text"))
    .collect()
}

#[test]
fn gpui_mid_turn() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let mut j = Journey::new("gpui_mid_turn", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let (project, ws, id) = io.handle().block_on(async {
        let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let view = create_workstream(&mut j, &client, &project, "Mid-turn").await;
        let ws = text(&view, "/item/id");
        let (codex, ..) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "E2E_HELLO".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Codex),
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
        (project, ws, codex.id)
    });

    let mut shell = Shell::open(&io, &sandbox);
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.open_session(&ws, &id, SETTLE);
    shell.wait(SETTLE, |d| painted(d, "composer:input") && idle(d));
    shell.click("composer:input");

    j.step("Stop after Enter and a send now gives both messages back");
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("first note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["first note"]);
    shell.type_text("second note");
    shell.key("cmd-enter");
    let stop = shell.click("composer:stop");
    let (returned, _) = shell.wait(SETTLE, |d| {
        idle(d)
            && queued(d).is_empty()
            && d["session"]["composer"]["text"] == "first note\n\nsecond note"
    });
    let (moved_on, d) = shell.wait(PAST_THE_STOP_CHECK, |d| !idle(d));
    let opened = turns_opened(&sandbox, &id);
    j.guard(
        "both wait in the composer, codex opens no turn for either, and the chat stays live",
        working
            && waiting
            && stop
            && returned
            && !moved_on
            && opened == ["E2E_HELLO", "E2E_SLOW run it"],
        json!({ "chat": brief(&d), "turnsOpened": opened }),
    );
    shell.type_text(" please");
    let typed = text(&shell.dump(), "/session/composer/text");
    shell.key("enter");
    let (answered, d) = shell.wait(SETTLE, |d| idle(d) && last_kind(d) == Some("assistant"));
    j.guard(
        "with no click on the box, typing goes on at their end and Enter sends them",
        typed == "first note\n\nsecond note please" && answered,
        json!({ "typed": typed, "chat": brief(&d) }),
    );

    j.step("the Stop key pressed from the transcript puts the message and the caret in the box");
    shell.fill("composer:input", "E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("a note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["a note"]);
    let away = shell.click("transcript");
    let (_, stop) = shell.chord("session.stop");
    let (returned, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && d["session"]["composer"]["text"] == "a note"
    });
    shell.type_text(" more");
    let typed = text(&shell.dump(), "/session/composer/text");
    shell.key("enter");
    let (answered, d) = shell.wait(SETTLE, |d| idle(d) && last_kind(d) == Some("assistant"));
    j.guard(
        "typing goes on at its end and Enter sends it",
        working && waiting && away && stop && returned && typed == "a note more" && answered,
        json!({ "typed": typed, "chat": brief(&d) }),
    );

    j.step("a message Stop gives back leaves the search box its focus");
    shell.fill("composer:input", "E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("late note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["late note"]);
    shell.link().stalled.store(true, Ordering::Relaxed);
    let stop = shell.click("composer:stop");
    let (_, searching) = shell.chord("search.open");
    let held = queued(&shell.dump()) == ["late note"];
    shell.link().stalled.store(false, Ordering::Relaxed);
    let (returned, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && d["session"]["composer"]["text"] == "late note"
    });
    shell.type_text("zebra");
    let d = shell.dump();
    let typed = text(&d, "/session/composer/text");
    let open = d["shell"]["overlay"]["kind"] == "search";
    j.guard(
        "what is typed next goes to the search",
        working && waiting && stop && searching && held && returned && open && typed == "late note",
        json!({ "composer": typed, "searchOpen": open }),
    );
    shell.key("escape");
    shell.click("composer:input");
    shell.clear_field();

    j.step("a message handed back while the desktop was away is sent when it returns");
    shell.type_text("E2E_WRITES a long answer");
    shell.key("enter");
    let (writing, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && last_kind(d) == Some("assistant")
    });
    shell.type_text("E2E_HELLO my follow-up");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["E2E_HELLO my follow-up"]);
    shell.link().cut(true);
    io.handle()
        .block_on(client.interrupt_session(id.clone()))
        .expect("interrupt_session");
    shell.wait(Duration::from_secs(2), |_| false);
    shell.link().cut(false);
    let (sent, d) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && last_kind(d) == Some("assistant")
    });
    let opened = turns_opened(&sandbox, &id);
    j.guard(
        "it opens the next turn and is answered once, and nothing stays queued",
        writing
            && waiting
            && sent
            && opened
                .iter()
                .filter(|t| *t == "E2E_HELLO my follow-up")
                .count()
                == 1,
        json!({ "chat": brief(&d), "turnsOpened": opened }),
    );

    j.step("a message whose reply was lost with the link stays queued, and is answered once");
    shell.type_text("E2E_LONG run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.link().stalled.store(true, Ordering::Relaxed);
    shell.type_text("third note");
    shell.key("enter");
    let read = || {
        let rows = io.handle().block_on(client.get_session_log(id.clone()));
        rows.expect("get_session_log")
            .iter()
            .filter(|row| matches!(&row.event, SessionEvent::UserMessage { text, .. } if text == "third note"))
            .count()
    };
    let (taken, _) = shell.wait(SETTLE, |_| read() == 1);
    shell.link().cut(true);
    shell.link().stalled.store(false, Ordering::Relaxed);
    let (away, d) = shell.wait(SETTLE, |d| d["session"]["link"] == "detached");
    let kept = queued(&d) == ["third note"];
    shell.link().cut(false);
    let (settled, d) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && last_kind(d) == Some("assistant")
    });
    let times = read();
    j.guard(
        "the composer stays empty and the message shows once",
        working
            && taken
            && away
            && kept
            && settled
            && d["session"]["composer"]["text"] == ""
            && times == 1,
        json!({ "keptQueued": kept, "chat": brief(&d), "timesSent": times }),
    );

    j.step("another desktop's Stop leaves the chat running once the message it handed back opens a turn");
    let mut second = Shell::open_as(&io, &sandbox, "second", |config| config);
    second.wait(SETTLE, |d| painted(d, &row));
    second.click(&row);
    second.open_session(&ws, &id, SETTLE);
    second.wait(SETTLE, |d| painted(d, "composer:input") && idle(d));
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (behind, _) = second.wait(SETTLE, |d| painted(d, "composer:pull"));
    second.click("composer:pull");
    let (pulled, _) = second.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("fourth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["fourth note"]);
    second.click("composer:input");
    let (_, stop) = second.chord("session.stop");
    let (answered, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && last_kind(d) == Some("assistant")
    });
    second.wait(PAST_THE_STOP_CHECK, |_| false);
    let (_, d) = shell.wait(PAST_THE_STOP_CHECK, |d| last_kind(d) == Some("exit"));
    j.guard(
        "the message is answered and nothing force-stops the chat",
        behind
            && pulled
            && waiting
            && stop
            && answered
            && idle(&d)
            && d["session"]["state"] == "running",
        json!({ "chat": brief(&d) }),
    );
    second.quit();

    j.step("clicking Send keeps the caret in the chat box");
    shell.click("composer:input");
    shell.type_text("E2E_HELLO sent by mouse");
    let clicked = shell.click("composer:send");
    let (replied, _) = shell.wait(SETTLE, |d| idle(d) && last_kind(d) == Some("assistant"));
    shell.type_text("still focused");
    let typed = text(&shell.dump(), "/session/composer/text");
    j.guard(
        "typing right after clicking Send stays in the composer",
        clicked && replied && typed == "still focused",
        json!({ "clicked": clicked, "typed": typed }),
    );
    shell.clear_field();

    j.step("Stop and send now withdraw a Codex approval without marking it denied");
    shell.type_text("E2E_ASKS first approval");
    shell.key("enter");
    let (asked_stop, _) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    let stopped = shell.click("composer:stop");
    let (settled_stop, d_stop) = shell.wait(SETTLE, |d| {
        idle(d) && d["session"]["pendingPermission"].is_null()
    });
    let stop_perms = d_stop["session"]["rows"].as_array().map_or(0, |rows| {
        rows.iter().filter(|r| r["kind"] == "permission").count()
    });
    shell.type_text("E2E_ASKS second approval");
    shell.key("enter");
    let (asked_now, _) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    shell.type_text("E2E_HELLO skip approval");
    shell.key("cmd-enter");
    let (settled_now, d_now) = shell.wait(SETTLE, |d| {
        idle(d)
            && queued(d).is_empty()
            && d["session"]["pendingPermission"].is_null()
            && d["session"]["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["text"] == "E2E_HELLO skip approval"))
    });
    let now_perms = d_now["session"]["rows"].as_array().map_or(0, |rows| {
        rows.iter().filter(|r| r["kind"] == "permission").count()
    });
    j.guard(
        "neither Stop nor send now leaves a denied permission row",
        asked_stop
            && stopped
            && settled_stop
            && stop_perms == 0
            && asked_now
            && settled_now
            && now_perms == 0,
        json!({ "stopPermissions": stop_perms, "nowPermissions": now_perms }),
    );

    j.step("two rapid Codex send now messages keep their order");
    shell.type_text("E2E_LONG first work");
    shell.key("enter");
    let (running, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("E2E_NOW_ONE");
    shell.key("cmd-enter");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        shell.cx.run_until_parked();
        let d = shell.dump();
        if d["session"]["streaming"] == false
            || d["session"]["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["text"] == "E2E_NOW_ONE"))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    shell.type_text("E2E_NOW_TWO");
    shell.key("cmd-enter");
    let (done, d) = shell.wait(SETTLE, |d| {
        idle(d)
            && queued(d).is_empty()
            && d["session"]["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["text"] == "E2E_NOW_TWO"))
    });
    let order: Vec<String> = d["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "user")
        .filter_map(|r| r["text"].as_str())
        .filter(|t| *t == "E2E_NOW_ONE" || *t == "E2E_NOW_TWO")
        .map(str::to_string)
        .collect();
    j.guard(
        "the first send now lands before the second in the transcript",
        running && done && order == ["E2E_NOW_ONE", "E2E_NOW_TWO"],
        json!({ "order": order }),
    );

    j.step("Stop closes a Codex sub-agent ask after the main turn ended");
    let req_log = sandbox
        .root
        .join("agent-control")
        .join(&id)
        .join("requests.log");
    shell.type_text("E2E_CHILD_ASKS go");
    shell.key("enter");
    let (child_asked, _) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    let before_stop = std::fs::read_to_string(&req_log)
        .unwrap_or_default()
        .lines()
        .count();
    let child_stopped = shell.click("composer:stop");
    let (child_cleared, d_child) = shell.wait(SETTLE, |d| {
        idle(d) && d["session"]["pendingPermission"].is_null()
    });
    let sent_decline = std::fs::read_to_string(&req_log)
        .unwrap_or_default()
        .lines()
        .skip(before_stop)
        .any(|line| line.contains("9100") && line.contains("decline"));
    let open_asks = io
        .handle()
        .block_on(client.list_session_turns(id.clone(), hyprlayer_core::models::LogCursor::Tail, 1))
        .expect("list_session_turns")
        .open_request_ids
        .unwrap_or_default();
    let child_perms = d_child["session"]["rows"].as_array().map_or(0, |rows| {
        rows.iter().filter(|r| r["kind"] == "permission").count()
    });
    j.guard(
        "Stop declines the sub-agent ask in Codex, clears open_request_ids, and leaves no denied row",
        child_asked
            && child_stopped
            && child_cleared
            && sent_decline
            && open_asks.is_empty()
            && child_perms == 0,
        json!({
            "sentDecline": sent_decline,
            "openAsks": open_asks,
            "permissionRows": child_perms,
        }),
    );

    j.step("reconnect failures keep handed-over ids and remote rewinds hand them back");
    let store_ok = verify_store_handback_rules();
    j.guard(
        "attach_failed and restore(live=false) keep delivered ids, remote rewinds hand back only unsettled ones, and taken messages are never resent",
        store_ok == (true, true, true, true),
        json!({
            "disconnectNoDoubleSend": store_ok.0,
            "failedListKeepsId": store_ok.1,
            "rewindHandsBack": store_ok.2,
            "rewindAfterTakenNoResend": store_ok.3,
        }),
    );

    shell.quit();
    j.finish();
}

fn verify_store_handback_rules() -> (bool, bool, bool, bool) {
    use hyprlayer_core::SessionEvent;
    use hyprlayer_core::models::{
        ExitOutcome, LogCursor, SessionLogEntry, SessionRev, SessionStreamItem,
    };
    use hyprlayer_desktop::features::session::store::{
        self, Attached, Ctx, Effect, Fetched, Meta, QueuedMessage, Read, ReadFor, Revs, Timing,
        Unsent,
    };
    use hyprlayer_proto::WireError;
    use hyprlayer_server::streams::SessionFrame;
    use std::cell::Cell;

    let minted = Cell::new(0);
    let mint = || {
        minted.set(minted.get() + 1);
        format!("m-{}", minted.get())
    };
    let ctx = Ctx {
        now: 1.0,
        self_id: Some("desk"),
        mint: &mint,
        send_now: true,
    };
    let kept = QueuedMessage {
        client_message_id: Some("m1".into()),
        held_after_seq: Some(50),
        timing: Timing::NextStep,
        ..QueuedMessage::new("held note".into(), Vec::new(), None)
    };
    let meta = |queued| Meta {
        id: "s1".into(),
        workstream_id: "w1".into(),
        stage: Stage::General,
        harness: Harness::Claude,
        permission_mode: None,
        unsent: Unsent {
            queued,
            unechoed: Vec::new(),
        },
    };
    let empty_read = || Read {
        entries: Vec::new(),
        cursor: LogCursor::Empty,
        revs: Some(Revs {
            rev: 0,
            reset_rev: 0,
        }),
        open: None,
    };
    let attach = |running: bool| Attached {
        harness: Harness::Claude,
        permission_mode: None,
        turn_started_at: running.then_some(1.0),
    };

    let (mut e, _) = store::restore(meta(vec![kept.clone()]), &empty_read(), true, &ctx);
    store::attach_failed(&mut e, WireError::disconnected(), 1, &ctx);
    store::resync(&mut e, true, true);
    store::read_landed(
        &mut e,
        ReadFor::Resume { attempt: 1 },
        Fetched::Onto(empty_read()),
        &ctx,
    );
    let reattached = store::attached(&mut e, attach(true), Vec::new(), &ctx);
    let no_double_send = !reattached.iter().any(|ef| matches!(ef, Effect::Send(_)))
        && e.queued[0].client_message_id.as_deref() == Some("m1");

    let (e_list, _) = store::restore(meta(vec![kept.clone()]), &empty_read(), false, &ctx);
    let failed_list_keeps = e_list.queued[0].client_message_id.as_deref() == Some("m1");

    let row = |seq, event| SessionLogEntry {
        seq,
        kind: String::new(),
        event,
        created_at: seq as f64,
    };
    let user = |text: &str| SessionEvent::UserMessage {
        text: text.into(),
        stage: None,
        prompt_name: None,
        client_message_id: None,
        author: None,
        attachments: Vec::new(),
    };
    let first_turn = vec![
        row(0, user("first")),
        row(
            1,
            SessionEvent::AssistantText {
                text: "ok".into(),
                parent_id: None,
                injected: false,
                auth_required: false,
            },
        ),
        row(
            2,
            SessionEvent::TurnDone {
                cost_usd: None,
                num_turns: None,
                context_tokens: None,
                turn_status: None,
                thread_tokens: None,
                cut_by: None,
            },
        ),
    ];
    let mut before = first_turn.clone();
    before.push(row(3, user("second")));
    before.push(row(
        4,
        SessionEvent::ToolUse {
            id: "t1".into(),
            name: "Bash".into(),
            input: "{}".into(),
            parent_id: None,
        },
    ));
    let (mut r, _) = store::restore(
        meta(Vec::new()),
        &Read {
            entries: before,
            cursor: LogCursor::After {
                seq: 4,
                created_at: 4.0,
            },
            revs: Some(Revs {
                rev: 4,
                reset_rev: 0,
            }),
            open: None,
        },
        true,
        &ctx,
    );
    store::attached(&mut r, attach(true), Vec::new(), &ctx);
    store::send_message(
        &mut r,
        QueuedMessage {
            timing: Timing::NextStep,
            ..QueuedMessage::new("held note".into(), Vec::new(), None)
        },
        &ctx,
    );
    store::dispatch(
        &mut r,
        SessionFrame::Item(SessionStreamItem {
            seq: Some(3),
            created_at: Some(3.0),
            rev: 5,
            author: None,
            event: SessionEvent::Rewound {},
        }),
        &ctx,
    );
    store::reload(&mut r, true);
    let mut after = first_turn;
    after.push(row(3, SessionEvent::Rewound {}));
    after.push(row(
        4,
        SessionEvent::Exited {
            outcome: ExitOutcome::Killed,
            code: None,
            stderr_tail: String::new(),
        },
    ));
    store::read_landed(
        &mut r,
        ReadFor::Resume { attempt: 1 },
        Fetched::Whole(Read {
            entries: after,
            cursor: LogCursor::After {
                seq: 4,
                created_at: 4.0,
            },
            revs: Some(Revs {
                rev: 6,
                reset_rev: 5,
            }),
            open: None,
        }),
        &ctx,
    );
    let flushed = store::attached(&mut r, attach(false), Vec::new(), &ctx);
    let rewind_hands_back = flushed.iter().any(|ef| matches!(ef, Effect::Send(_)));

    let (mut t, _) = store::restore(meta(vec![kept]), &empty_read(), true, &ctx);
    store::attached(&mut t, attach(true), Vec::new(), &ctx);
    store::stream_lost(&mut t);
    let watch = SessionRev {
        session_id: "s1".into(),
        rev: 9,
        reset_rev: 9,
        working: false,
        in_flight: 0,
        viewers: Vec::new(),
    };
    store::polled(&mut t, &watch, &ctx);
    store::reload(&mut t, true);
    let took = SessionEvent::UserMessage {
        text: "held note".into(),
        stage: None,
        prompt_name: None,
        client_message_id: Some("m1".into()),
        author: None,
        attachments: Vec::new(),
    };
    let done = SessionEvent::TurnDone {
        cost_usd: None,
        num_turns: None,
        context_tokens: None,
        turn_status: None,
        thread_tokens: None,
        cut_by: None,
    };
    let landed = store::read_landed(
        &mut t,
        ReadFor::Resume { attempt: 1 },
        Fetched::Whole(Read {
            entries: vec![
                row(51, took),
                row(52, done),
                row(53, SessionEvent::Rewound {}),
            ],
            cursor: LogCursor::After {
                seq: 53,
                created_at: 53.0,
            },
            revs: Some(Revs {
                rev: 9,
                reset_rev: 9,
            }),
            open: None,
        }),
        &ctx,
    );
    let att = store::attached(&mut t, attach(false), Vec::new(), &ctx);
    let dup_sends = landed
        .iter()
        .chain(&att)
        .filter(|ef| matches!(ef, Effect::Send(_)))
        .count();
    let rewind_after_taken_no_resend = dup_sends == 0 && t.queued.is_empty();

    (
        no_double_send,
        failed_list_keeps,
        rewind_hands_back,
        rewind_after_taken_no_resend,
    )
}
