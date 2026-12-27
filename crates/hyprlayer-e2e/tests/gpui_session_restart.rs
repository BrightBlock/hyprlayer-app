//! An open chat tab in the GPUI client across a server restart. The desktop reattaches only what
//! the server runs when it reconnects; the restart's wake resumes a session moments later, with an
//! unattributed turn. Here the session is idle at the restart, so the tab settles detached, and an
//! unannounced client then resumes it with an unattributed turn, as the wake does after a race the
//! scenario can't time. The tab must follow that turn as the server's own: attached, its composer
//! busy only while the turn runs, and never another device's turns to pull. Against `goal_stub`'s
//! claude. Needs `--features gpui`.

use std::time::{Duration, Instant};

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, draw_requested_frames, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
/// How long a tab is watched for a busy composer or a sync notice.
const WATCH: Duration = Duration::from_secs(3);

fn start(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, input: &str) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            input.into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    io.handle()
        .block_on(j.call(
            client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    session.id
}

fn busy(d: &Value) -> bool {
    let s = &d["session"];
    s["streaming"] == true
        || ["starting", "awaiting_permission", "awaiting_question"]
            .contains(&s["state"].as_str().unwrap_or_default())
        || !s["pendingPermission"].is_null()
        || !s["pendingQuestion"].is_null()
}

/// What the composer shows: whether its session reads busy, and the sync notice above it.
fn composer(d: &Value) -> Value {
    let s = &d["session"];
    json!({
        "busy": busy(d),
        "state": s["state"],
        "link": s["link"],
        "phase": s["phase"],
        "notice": s["composer"]["notice"],
    })
}

fn in_sync(c: &Value) -> bool {
    c["phase"] == "inSync" && c["notice"].is_null()
}

fn users(d: &Value) -> usize {
    d["session"]["kinds"]
        .as_array()
        .map_or(0, |kinds| kinds.iter().filter(|k| *k == "user").count())
}

fn replies(d: &Value, marker: &str) -> usize {
    d["session"]["rows"].as_array().map_or(0, |rows| {
        rows.iter()
            .filter(|r| r["kind"] == "assistant")
            .filter_map(|r| r["text"].as_str())
            .map(|t| t.matches(marker).count())
            .sum()
    })
}

fn auth_card(d: &Value) -> Option<String> {
    d["painted"].as_array()?.iter().find_map(|p| {
        let id = p.as_str()?.strip_prefix("auth:")?.strip_suffix(":retry")?;
        Some(id.to_string())
    })
}

fn at_rest(d: &Value, session: &str, shown: usize) -> bool {
    d["session"]["id"] == session && !busy(d) && users(d) == shown
}

/// Every distinct composer state the tab shows in `within`.
fn watch(shell: &mut Shell, within: Duration) -> Vec<Value> {
    let deadline = Instant::now() + within;
    let mut seen: Vec<Value> = Vec::new();
    while Instant::now() < deadline {
        draw_requested_frames(&mut shell.cx);
        let now = composer(&shell.dump());
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        std::thread::sleep(Duration::from_millis(50));
        shell.cx.executor().advance_clock(Duration::from_millis(50));
    }
    seen
}

#[test]
fn gpui_session_restart() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_session_restart", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Restart"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    let sid = start(&io, &mut j, &client, &ws, "E2E_FIRST");
    j.alias(&sid, "$SESSION");

    j.step("the desktop opens the session, attached to its harness");
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = shell.open_session(&ws, &sid, SETTLE);
    let (rests, d) = shell.wait(SETTLE, |d| {
        at_rest(d, &sid, 1) && d["session"]["link"] == "attached"
    });
    j.guard(
        "its tab rests on the first turn, attached",
        shown && rests,
        json!({ "composer": composer(&d) }),
    );

    j.step("the server restarts with the session idle, and the tab settles detached");
    let stopped = io.handle().block_on(server.shutdown(&client));
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    // Retry skips the paced wait, as a person does.
    let retried = shell
        .wait(SETTLE, |d| {
            painted(d, "recovery-retry") || d["connection"]["state"] == "connected"
        })
        .0
        && (!painted(&shell.dump(), "recovery-retry") || shell.click("recovery-retry"));
    // WHY: the lost stream leaves the tab detached at once; it reads idle only once the reconnect's read lands.
    let (detached, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected"
            && d["session"]["link"] == "detached"
            && d["session"]["state"] == "idle"
            && at_rest(d, &sid, 1)
    });
    let seen = watch(&mut shell, WATCH);
    j.guard(
        "the reconnected tab rests detached, not busy and in sync",
        stopped.status.success()
            && lost
            && retried
            && detached
            && seen.iter().all(|c| c["busy"] == false && in_sync(c)),
        json!({ "seen": seen }),
    );

    j.step("an unattributed turn resumes the session, as the restart's wake does");
    goal_stub::control_for(&sandbox, &sid, "hold", "2");
    let (_, _, wake_stream, wake_events) = io
        .handle()
        .block_on(client.resume_session_stream(sid.clone(), None, None, None, None))
        .expect("resume the session");
    io.handle()
        .block_on(j.call(
            &client,
            Request::SendUserMessage {
                session_id: sid.clone(),
                text: "E2E_WAKE".into(),
                attached_docs: Vec::new(),
                prompt_name: None,
                client_message_id: None,
                base_rev: None,
            },
        ))
        .expect("send_user_message");
    let (follows, d) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == "attached" && busy(d) && users(d) == 2
    });
    let seen = watch(&mut shell, WATCH);
    j.guard(
        "the tab attaches and shows the running turn as the server's own, with nothing to pull",
        follows && seen.iter().all(|c| c["busy"] == true && in_sync(c)),
        json!({ "composer": composer(&d), "seen": seen, "users": users(&d) }),
    );

    j.step("the turn ends and the composer rests");
    goal_stub::control(&sandbox, "release", "");
    let (rests, _) = shell.wait(SETTLE, |d| at_rest(d, &sid, 2));
    let seen = watch(&mut shell, WATCH);
    j.guard(
        "the composer is not busy once the turn ends, and stays in sync",
        rests && seen.iter().all(|c| c["busy"] == false && in_sync(c)),
        json!({ "seen": seen }),
    );
    let _ = io.handle().block_on(client.cancel_stream(wake_stream));
    drop(wake_events);

    j.step("the desktop's next send runs as its own turn");
    let focused = shell.click("composer:input");
    shell.type_text("E2E_AFTER");
    shell.key("enter");
    let (answered, d) = shell.wait(SETTLE, |d| at_rest(d, &sid, 3));
    let seen = watch(&mut shell, WATCH);
    j.guard(
        "its turn runs and ends with no sync notice",
        focused && answered && seen.iter().all(|c| c["busy"] == false && in_sync(c)),
        json!({ "composer": composer(&d), "seen": seen }),
    );

    j.step("the server is killed while the tab streams a reply, and the tab reconnects");
    goal_stub::control(
        &sandbox,
        "script",
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"E2E_HALF a reply"}},"session_id":"{sid}","parent_tool_use_id":null}"#,
    );
    goal_stub::control(&sandbox, "script-hold", "");
    let focused = shell.click("composer:input");
    shell.type_text("E2E_KILLED");
    shell.key("enter");
    let (streams, _) = shell.wait(SETTLE, |d| busy(d) && replies(d, "E2E_HALF") == 1);
    watch(&mut shell, WATCH);
    let crashed = io.handle().block_on(server.crash());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    goal_stub::clear(&sandbox, "script");
    goal_stub::clear(&sandbox, "script-hold");
    goal_stub::control(&sandbox, "release", "");
    std::thread::sleep(Duration::from_secs(1));
    goal_stub::clear(&sandbox, "release");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    shell.wait(SETTLE, |d| {
        painted(d, "recovery-retry") || d["connection"]["state"] == "connected"
    });
    if painted(&shell.dump(), "recovery-retry") {
        shell.click("recovery-retry");
    }
    let (woken, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && at_rest(d, &sid, 5)
    });
    watch(&mut shell, WATCH);
    let d = shell.dump();
    j.guard(
        "the half reply is in the tab once, and the restart's wake ran after it",
        focused
            && streams
            && crashed
            && lost
            && woken
            && at_rest(&d, &sid, 5)
            && replies(&d, "E2E_HALF") == 1,
        json!({ "shown": replies(&d, "E2E_HALF"), "users": users(&d), "kinds": d["session"]["kinds"] }),
    );

    j.step("a start the server's stop cuts off offers Retry first");
    let cut = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Cut off"));
    let cut = text(&cut, "/item/id");
    j.alias(&cut, "$WS_CUT");
    goal_stub::control(&sandbox, "noinit", "");
    let card = format!("workstreams:{cut}");
    shell.wait(SETTLE, |d| painted(d, &card));
    shell.click(&card);
    shell.wait(SETTLE, |d| {
        painted(d, "composer:input") && d["session"]["id"] != sid.as_str()
    });
    let focused = shell.click("composer:input");
    shell.type_text("E2E_CUT_OFF");
    shell.key("enter");
    let recorded = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        let rows = io.handle().block_on(client.list_sessions(cut.clone()));
        rows.is_ok_and(|rows| rows.len() == 1)
    });
    let crashed = io.handle().block_on(server.crash());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    goal_stub::clear(&sandbox, "noinit");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    shell.wait(SETTLE, |d| {
        painted(d, "recovery-retry") || d["connection"]["state"] == "connected"
    });
    if painted(&shell.dump(), "recovery-retry") {
        shell.click("recovery-retry");
    }
    let (offered, d) = shell.wait(SETTLE, |d| auth_card(d).is_some());
    let [retry, settings] = ["retry", "settings"].map(|button| {
        let id = auth_card(&d).unwrap_or_default();
        shell.bounds_of(&format!("auth:{id}:{button}"))
    });
    j.guard(
        "the card under the failed start puts Retry ahead of the harness's settings",
        focused
            && recorded
            && crashed
            && lost
            && offered
            && retry
                .zip(settings)
                .is_some_and(|(retry, settings)| retry.left() < settings.left()),
        json!({ "offered": offered }),
    );

    j.step("shutdown");
    let stopped = io.handle().block_on(server.shutdown(&client));
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success(),
        json!({}),
    );
    j.finish();
}
