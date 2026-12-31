use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use hyprlayer_core::models::SessionLogEntry;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_desktop::features::session::store::STOP_ESCALATION;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, codex_lead_stub, json, text};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const PAST_THE_STOP_CHECK: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(3);
const BEFORE_A_POLL: Duration = Duration::from_secs(5);
const WRITES_LAND: Duration = Duration::from_secs(1);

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
    requests(sandbox, session, &["turn/start"])
}

fn requests(sandbox: &Sandbox, session: &str, methods: &[&str]) -> Vec<String> {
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
    .filter(|request| methods.contains(&request["method"].as_str().unwrap_or_default()))
    .map(|request| text(&request, "/params/input/0/text"))
    .collect()
}

fn user_messages(log: &[SessionLogEntry]) -> Vec<String> {
    log.iter()
        .filter_map(|row| match &row.event {
            SessionEvent::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn gpui_mid_turn() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    codex_lead_stub::write_control(&sandbox, "rewind-refused", "");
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
    shell.key(if mac() { "cmd-enter" } else { "ctrl-enter" });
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
    let last_stop = Instant::now();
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
    // WHY: the last Stop's check then comes due before this one's turn has ended.
    let due = STOP_ESCALATION.saturating_sub(last_stop.elapsed());
    shell.wait(due.saturating_sub(Duration::from_millis(500)), |_| false);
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

    j.step("send now withdraws a Codex approval without marking it denied");
    shell.type_text("E2E_ASKS approval");
    shell.key("enter");
    let (asked_now, _) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    shell.type_text("E2E_HELLO skip approval");
    shell.key(if mac() { "cmd-enter" } else { "ctrl-enter" });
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
        "send now leaves no denied permission row",
        asked_now && settled_now && now_perms == 0,
        json!({ "nowPermissions": now_perms }),
    );

    let sent = || {
        let rows = io.handle().block_on(client.get_session_log(id.clone()));
        user_messages(&rows.expect("get_session_log"))
    };
    let rewind_to = |said: &str| {
        let turn = sent().iter().rposition(|t| t == said).expect("the turn") as u32 + 1;
        io.handle()
            .block_on(client.rewind_session_stream(id.clone(), turn, None))
            .map(|(_, _, _, events)| events)
    };
    let given = |said: &str| {
        let asked = requests(&sandbox, &id, &["turn/start", "turn/steer"]);
        asked.iter().filter(|text| *text == said).count()
    };

    j.step("a connection lost twice sends a waiting message once");
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("fifth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["fifth note"]);
    let reached = shell.wait(SETTLE, |_| given("fifth note") == 1).0;
    let mut back = true;
    for _ in 0..2 {
        shell.link().cut(true);
        back &= shell.wait(SETTLE, |d| d["session"]["link"] == "detached").0;
        shell.link().cut(false);
        back &= shell.wait(SETTLE, |d| d["session"]["link"] == "attached").0;
    }
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "it still waits, and codex was given it once",
        working
            && waiting
            && reached
            && back
            && queued(&d) == ["fifth note"]
            && given("fifth note") == 1,
        json!({ "chat": brief(&d), "given": given("fifth note") }),
    );

    j.step("a server that may not know a repeated message is not asked about one again");
    let asks = |shell: &mut Shell, features: &[&str]| {
        let before = shell.link().said("fifth note");
        shell.link().hide_features(features);
        shell.link().cut(true);
        let away = shell.wait(SETTLE, |d| d["session"]["link"] == "detached").0;
        shell.link().cut(false);
        let back = shell.wait(SETTLE, |d| d["session"]["link"] == "attached").0;
        shell.wait(QUIET, |_| false);
        (away && back).then(|| shell.link().said("fifth note") - before)
    };
    let older = asks(&mut shell, &["send_repeats"]);
    let older_keeps = queued(&shell.dump()) == ["fifth note"];
    let newer = asks(&mut shell, &[]);
    let d = shell.dump();
    j.guard(
        "only one that says it knows repeats is, and the message waits either way",
        older == Some(0) && older_keeps && newer == Some(1) && queued(&d) == ["fifth note"],
        json!({ "older": older, "olderKeeps": older_keeps, "newer": newer, "chat": brief(&d) }),
    );

    j.step("another device rewinds while this one is closed");
    shell.type_text("sixth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["fifth note", "sixth note"]);
    let reached = shell.wait(SETTLE, |_| given("sixth note") == 1).0;
    let proxy = shell.quit();
    let before = sent();
    let refused = rewind_to("E2E_SLOW run it").err().map(|e| e.code);
    let uncut = sent() == before;
    let mut shell = Shell::open_again(&io, &sandbox, proxy);
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.open_session(&ws, &id, SETTLE);
    let (in_place, d) = shell.wait(SETTLE, |d| queued(d) == ["fifth note", "sixth note"]);
    j.guard(
        "codex can't take the running turn back, so nothing is cut and what waited stays in place",
        refused.as_deref() == Some("rewind_refused") && uncut && in_place,
        json!({ "refused": refused, "uncut": uncut, "chat": brief(&d) }),
    );
    io.handle()
        .block_on(client.interrupt_session(id.clone()))
        .expect("interrupt_session");
    let (settled, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:input") && idle(d) && queued(d).is_empty()
    });
    shell.click("composer:input");
    shell.type_text("seventh note");
    shell.key("enter");
    shell.wait(SETTLE, |_| {
        sent().last().is_some_and(|t| t == "seventh note")
    });
    let notes: Vec<String> = (sent().into_iter())
        .filter(|t| ["fifth note", "sixth note", "seventh note"].contains(&t.as_str()))
        .collect();
    let (answered, d) = shell.wait(SETTLE, |d| idle(d) && last_kind(d) == Some("assistant"));
    j.guard(
        "what waited is sent once and in order, before what is written next",
        waiting
            && reached
            && settled
            && answered
            && notes == ["fifth note", "sixth note", "seventh note"],
        json!({ "sent": notes, "chat": brief(&d) }),
    );

    j.step("another device rewinds past a message this one never saw taken in");
    shell.type_text("E2E_LONG rewound");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.link().stalled.store(true, Ordering::Relaxed);
    shell.type_text("eighth note");
    shell.key("enter");
    let (taken, _) = shell.wait(SETTLE, |_| sent().iter().any(|t| t == "eighth note"));
    let proxy = shell.quit();
    let events = rewind_to("E2E_LONG rewound").expect("rewind_session");
    (proxy.as_ref().expect("the proxy"))
        .stalled
        .store(false, Ordering::Relaxed);
    let mut shell = Shell::open_again(&io, &sandbox, proxy);
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.open_session(&ws, &id, SETTLE);
    shell.wait(SETTLE, |d| painted(d, "composer:input") && idle(d));
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "it is not sent again",
        working && taken && queued(&d).is_empty() && given("eighth note") == 1,
        json!({ "chat": brief(&d), "given": given("eighth note") }),
    );
    drop(events);

    j.step("a message taken back as the link drops stays taken back");
    shell.click("composer:input");
    shell.type_text("E2E_WRITES once more");
    shell.key("enter");
    let (writing, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && last_kind(d) == Some("assistant")
    });
    shell.type_text("ninth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["ninth note"]);
    shell.wait(QUIET, |_| false);
    shell.link().cut(true);
    let taken_back = shell.click("queued:0:cancel");
    let (away, _) = shell.wait(SETTLE, |d| d["session"]["link"] == "detached");
    shell.link().cut(false);
    let (gone, d) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == "attached" && queued(d).is_empty()
    });
    io.handle()
        .block_on(client.interrupt_session(id.clone()))
        .expect("interrupt_session");
    let (settled, _) = shell.wait(SETTLE, idle);
    shell.wait(QUIET, |_| false);
    j.guard(
        "its chip goes and codex is never given it",
        writing
            && waiting
            && taken_back
            && away
            && gone
            && settled
            && given("ninth note") == 0
            && !sent().iter().any(|t| t == "ninth note"),
        json!({ "chat": brief(&d), "given": given("ninth note") }),
    );

    j.step("this desktop rewinds while its own message waits");
    shell.click("composer:input");
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("tenth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["tenth note"]);
    let reached = shell.wait(SETTLE, |_| given("tenth note") == 1).0;
    let turns = sent().len();
    let rewind_last = |shell: &mut Shell| {
        let d = shell.dump();
        let row = (d["session"]["rows"].as_array().into_iter().flatten().rev())
            .find(|r| r["kind"] == "user" && r["text"] == "E2E_SLOW run it")
            .map(|r| format!("row:{}", text(r, "/id")))
            .expect("the last message's row");
        shell.hover(&row) && shell.click(&format!("{row}:rewind"))
    };
    let asked = rewind_last(&mut shell);
    let (told, d) = shell.wait(SETTLE, |d| d["shell"]["toast"]["message"] == "Not rewound");
    let toast = d["shell"]["toast"]["body"].clone();
    let (stays, d) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == "attached" && queued(d) == ["tenth note"]
    });
    j.guard(
        "refused, it says why and the message stays in its place",
        working && waiting && reached && asked && told && stays && sent().len() == turns,
        json!({ "chat": brief(&d), "toast": toast }),
    );
    codex_lead_stub::write_control(&sandbox, "rewind", "the turn goes on");
    let asked = rewind_last(&mut shell);
    let (returned, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && text(d, "/session/composer/text").contains("tenth note")
    });
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "done, the message is back in the composer and is not sent on its own",
        asked && returned && sent().len() == turns - 1 && given("tenth note") == 1,
        json!({ "chat": brief(&d), "given": given("tenth note") }),
    );

    let told = |state: &str| {
        let rows = io.handle().block_on(client.get_session_log(id.clone()));
        let rows = rows.expect("get_session_log");
        let cut = (rows.iter()).rposition(|r| matches!(r.event, SessionEvent::Rewound { .. }));
        rows[cut.unwrap_or(0)..]
            .iter()
            .filter(|row| matches!(&row.event, SessionEvent::CommandLifecycle { state: s, .. } if s == state))
            .count()
    };
    let times = |d: &Value, note: &str| text(d, "/session/composer/text").matches(note).count();
    let come_back = |shell: &mut Shell| {
        shell.link().cut(true);
        shell.link().stalled.store(false, Ordering::Relaxed);
        let away = shell.wait(SETTLE, |d| d["session"]["link"] == "detached").0;
        shell.link().cut(false);
        away && shell.wait(SETTLE, |d| d["session"]["link"] == "attached").0
    };

    j.step("this desktop rewinds and the link drops before it hears that it worked");
    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("eleventh note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["eleventh note"]);
    let reached = shell.wait(SETTLE, |_| given("eleventh note") == 1).0;
    let turns = sent().len();
    shell.link().stalled.store(true, Ordering::Relaxed);
    let asked = rewind_last(&mut shell);
    let (rewound, _) = shell.wait(SETTLE, |_| {
        sent().len() == turns - 1 && told("cancelled") == 1
    });
    let back = come_back(&mut shell);
    shell.wait(SETTLE, |d| idle(d) && queued(d).is_empty());
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "the message is in the composer once and is not sent on its own",
        working
            && waiting
            && reached
            && asked
            && rewound
            && back
            && queued(&d).is_empty()
            && times(&d, "eleventh note") == 1
            && given("eleventh note") == 1
            && !sent().iter().any(|t| t == "eleventh note"),
        json!({ "chat": brief(&d), "given": given("eleventh note") }),
    );

    j.step("another device rewinds while messages of both wait");
    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("twelfth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["twelfth note"]);
    io.handle()
        .block_on(client.send_user_message(
            id.clone(),
            "their note".into(),
            Vec::new(),
            None,
            Some("their-note".into()),
            None,
        ))
        .expect("send_user_message");
    let (reached, _) = shell.wait(SETTLE, |_| {
        given("twelfth note") == 1 && given("their note") == 1
    });
    let events = rewind_to("E2E_SLOW run it");
    let rewound = events.is_ok();
    let (returned, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && times(d, "twelfth note") == 1
    });
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "this desktop gets its own back in the composer, once, and nothing of the other's",
        working
            && waiting
            && reached
            && rewound
            && returned
            && queued(&d).is_empty()
            && times(&d, "twelfth note") == 1
            && times(&d, "their note") == 0
            && given("twelfth note") == 1
            && given("their note") == 1,
        json!({ "chat": brief(&d), "given": given("twelfth note") }),
    );
    drop(events);

    j.step("the desktop crashes right after it hears that a rewind took its message back");
    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("fourteenth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["fourteenth note"]);
    let reached = shell.wait(SETTLE, |_| given("fourteenth note") == 1).0;
    let [drafts, unsent] =
        ["native-drafts.json", "native-unsent.json"].map(|name| shell.config_dir.join(name));
    let saved = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let (kept, _) = shell.wait(SETTLE, |_| saved(&unsent).contains("fourteenth note"));
    let still_queued = saved(&unsent);
    let asked = rewind_last(&mut shell);
    let (returned, _) = shell.wait(SETTLE, |d| {
        times(d, "fourteenth note") == 1 && !saved(&unsent).contains("fourteenth note")
    });
    let (draft, let_go) = (saved(&drafts), saved(&unsent));
    let crash = |mut shell: Shell, note: &str, draft: &str, queue: &str| {
        let proxy = shell.quit();
        std::thread::sleep(WRITES_LAND);
        std::fs::write(&drafts, draft).expect("restore the drafts");
        std::fs::write(&unsent, queue).expect("restore the unsent messages");
        shell = Shell::open_again(&io, &sandbox, proxy);
        shell.wait(SETTLE, |d| painted(d, &row));
        shell.click(&row);
        shell.open_session(&ws, &id, SETTLE);
        shell.wait(SETTLE, |d| painted(d, "composer:input") && idle(d));
        shell.wait(QUIET, |_| false);
        let d = shell.dump();
        let copies = times(&d, note);
        let quiet = queued(&d).is_empty()
            && given(note) == 1
            && !sent().iter().any(|t| t == note)
            && !saved(&unsent).contains(note);
        (shell, quiet.then_some(copies))
    };
    let (after, after_reply) = crash(shell, "fourteenth note", &draft, &let_go);
    j.guard(
        "the message is in the composer once and is not sent on its own",
        working && waiting && reached && kept && asked && returned && after_reply == Some(1),
        json!({ "returned": returned, "once": after_reply == Some(1) }),
    );
    let mut returning: Value = serde_json::from_str(&still_queued).expect("the unsent file");
    for held in returning
        .as_object_mut()
        .into_iter()
        .flatten()
        .map(|(_, v)| v)
    {
        held["returned"] = held["queued"].take();
        held["queued"] = json!([]);
    }
    let returning = returning.to_string();
    let (after, queue_behind) = crash(after, "fourteenth note", &draft, &still_queued);
    let (after, draft_first) = crash(after, "fourteenth note", &draft, &returning);
    let (after, draft_behind) = crash(after, "fourteenth note", "{}", &returning);
    shell = after;
    j.guard(
        "a crash between the two writes leaves one copy, and nothing is sent",
        [queue_behind, draft_first, draft_behind] == [Some(1); 3],
        json!({ "queueBehind": queue_behind, "draftFirst": draft_first, "draftBehind": draft_behind }),
    );

    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    shell.type_text("fifteenth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["fifteenth note"]);
    let reached = shell.wait(SETTLE, |_| given("fifteenth note") == 1).0;
    let blocked = drafts.with_extension("json.tmp");
    std::fs::create_dir(&blocked).expect("block the drafts file");
    let asked = rewind_last(&mut shell);
    let (returned, _) = shell.wait(SETTLE, |d| times(d, "fifteenth note") == 1);
    shell.wait(QUIET, |_| false);
    let back = come_back(&mut shell);
    shell.wait(QUIET, |_| false);
    let shown = times(&shell.dump(), "fifteenth note");
    let (draft, queue) = (saved(&drafts), saved(&unsent));
    let kept = !draft.contains("fifteenth note") && queue.contains("fifteenth note");
    std::fs::remove_dir(&blocked).expect("unblock the drafts file");
    let (let_go, _) = shell.wait(SETTLE, |_| {
        saved(&drafts).contains("fifteenth note") && !saved(&unsent).contains("fifteenth note")
    });
    shell.click("composer:input");
    shell.clear_field();
    let (cleared, _) = shell.wait(SETTLE, |_| !saved(&drafts).contains("fifteenth note"));
    let (after, ghost) = crash(shell, "fifteenth note", &saved(&drafts), &saved(&unsent));
    let (after, unwritten) = crash(after, "fifteenth note", &draft, &queue);
    shell = after;
    j.guard(
        "a draft that can't be written leaves the message saved, shown once and never sent",
        working
            && waiting
            && reached
            && asked
            && returned
            && back
            && shown == 1
            && kept
            && unwritten == Some(1),
        json!({ "shown": shown, "kept": kept, "afterCrash": unwritten }),
    );
    j.guard(
        "once the draft is written the saved copy goes, and a cleared message stays gone",
        let_go && cleared && ghost == Some(0),
        json!({ "letGo": let_go, "cleared": cleared, "afterClear": ghost }),
    );
    codex_lead_stub::clear_control(&sandbox, "rewind");

    j.step("the link drops after Stop takes a message back and before this desktop hears it");
    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_WRITES at length");
    shell.key("enter");
    let (writing, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && last_kind(d) == Some("assistant")
    });
    shell.type_text("thirteenth note");
    shell.key("enter");
    let (waiting, _) = shell.wait(SETTLE, |d| queued(d) == ["thirteenth note"]);
    shell.wait(QUIET, |_| false);
    let before = told("withdrawn");
    shell.link().stalled.store(true, Ordering::Relaxed);
    let stop = shell.click("composer:stop");
    let (withdrawn, _) = shell.wait(SETTLE, |_| told("withdrawn") == before + 1);
    let back = come_back(&mut shell);
    let (returned, _) = shell.wait(SETTLE, |d| {
        queued(d).is_empty() && times(d, "thirteenth note") == 1
    });
    io.handle()
        .block_on(client.interrupt_session(id.clone()))
        .expect("interrupt_session");
    let (settled, _) = shell.wait(SETTLE, idle);
    shell.wait(QUIET, |_| false);
    let d = shell.dump();
    j.guard(
        "it is in the composer once, and codex is never given it",
        writing
            && waiting
            && stop
            && withdrawn
            && back
            && returned
            && settled
            && times(&d, "thirteenth note") == 1
            && given("thirteenth note") == 0,
        json!({ "chat": brief(&d), "given": given("thirteenth note") }),
    );

    let init_turns = || {
        let opened = turns_opened(&sandbox, &id);
        opened
            .iter()
            .filter(|text| text.contains("AGENTS.md"))
            .count()
    };
    let interrupt = || {
        io.handle()
            .block_on(client.interrupt_session(id.clone()))
            .expect("interrupt_session");
    };
    let newest = |n: usize| {
        let asked = requests(&sandbox, &id, &["turn/start", "turn/steer"]);
        let newest = asked[asked.len().saturating_sub(n)..].to_vec();
        newest
            .into_iter()
            .map(|text| match text.contains("AGENTS.md") {
                true => "/init".to_string(),
                false => text,
            })
            .collect::<Vec<_>>()
    };

    j.step(
        "a command codex runs only between turns waits behind an approval, with a message after it",
    );
    shell.click("composer:input");
    shell.clear_field();
    shell.type_text("E2E_ASKS approval");
    shell.key("enter");
    let (asked, d) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    let approval = text(&d, "/session/pendingPermission/requestId");
    shell.type_text("/init ");
    shell.key("enter");
    shell.type_text("sixteenth note");
    shell.key("enter");
    let allowed = shell.click(&format!("permission:{approval}:allow"));
    shell.wait(QUIET, |_| false);
    let waiting = queued(&shell.dump());
    let ahead = given("sixteenth note");
    interrupt();
    let (settled, _) = shell.wait(SETTLE, |d| {
        idle(d) && queued(d).is_empty() && given("sixteenth note") == 1
    });
    j.guard(
        "once approved both wait for the turn's end, then go out once each in the order typed",
        asked
            && allowed
            && waiting == ["/init", "sixteenth note"]
            && ahead == 0
            && settled
            && init_turns() == 1
            && newest(2) == waiting,
        json!({ "waiting": waiting, "aheadInTheTurn": ahead, "sent": newest(2) }),
    );

    j.step("the turn ends before the reply to a message codex declined, with another behind it");
    shell.link().watch_replies();
    let back = come_back(&mut shell);
    shell.click("composer:input");
    shell.type_text("E2E_SLOW run it");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| last_kind(d) == Some("tool"));
    let declined = told("cancelled");
    shell.link().hold_replies("send_message_now");
    shell.type_text("/init ");
    shell.key(if mac() { "cmd-enter" } else { "ctrl-enter" });
    let (early, _) = shell.wait(SETTLE, |_| told("cancelled") == declined + 1);
    shell.type_text("seventeenth note");
    shell.key("enter");
    let (ended, _) = shell.wait(SETTLE, idle);
    shell.wait(QUIET, |_| false);
    let waiting = queued(&shell.dump());
    let ahead = given("seventeenth note");
    j.guard(
        "both wait for the reply, in the order typed",
        back && working
            && early
            && ended
            && waiting == ["/init", "seventeenth note"]
            && ahead == 0
            && init_turns() == 1,
        json!({ "waiting": waiting, "ahead": ahead }),
    );
    shell.link().release_replies();
    let (sent_on, _) = shell.wait(BEFORE_A_POLL, |d| {
        idle(d) && queued(d).is_empty() && given("seventeenth note") == 1
    });
    shell.wait(QUIET, |_| false);
    j.guard(
        "the reply sends them on by itself, once each in the order typed",
        sent_on && init_turns() == 2 && given("seventeenth note") == 1 && newest(2) == waiting,
        json!({ "sentByTheReply": sent_on, "sent": newest(2) }),
    );

    shell.quit();
    j.finish();
}
