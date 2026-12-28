use std::path::Path;
use std::time::Duration;

use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, codex_lead_stub, goal_stub, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const LEAD_START: Duration = Duration::from_secs(120);
const DIALOG: &str = "settings:harness:login:terminal";
const ASK_CARD: &str = "lead-ask-sign-in";
const COMPOSER_CARD: &str = "composer:lead-sign-in";
const USERS_LOGIN: &str = r#"{"stand-in":"the user's"}"#;

fn lead(d: &Value) -> &Value {
    &d["shell"]["lead"]
}

fn rows(d: &Value) -> &[Value] {
    lead(d)["chat"].as_array().map_or(&[], Vec::as_slice)
}

fn auth_row(d: &Value) -> Option<String> {
    rows(d)
        .iter()
        .find(|r| r["auth"] == json!(true))
        .map(|r| text(r, "/id"))
}

fn transcript_card(d: &Value) -> bool {
    auth_row(d).is_some_and(|id| painted(d, &format!("auth:{id}:sign-in")))
}

fn settings_button(d: &Value) -> bool {
    auth_row(d).is_some_and(|id| painted(d, &format!("auth:{id}:settings")))
}

fn sent(io: &Io, client: &RpcClient, session: &str, message: &str) -> usize {
    io.handle()
        .block_on(client.get_session_log(session.to_string()))
        .expect("get_session_log")
        .iter()
        .filter(|entry| {
            matches!(&entry.event, SessionEvent::UserMessage { text, .. } if text.contains(message))
        })
        .count()
}

fn heard(d: &Value, replies: usize) -> bool {
    let count = (rows(d).iter())
        .filter(|r| r["kind"] == "assistant" && text(r, "/text").contains("codex lead heard turn"))
        .count();
    count == replies && lead(d)["busy"] == json!(false)
}

fn asks_for_sign_in(io: &Io, client: &RpcClient, session: &str) -> bool {
    io.handle()
        .block_on(client.get_session_log(session.to_string()))
        .expect("get_session_log")
        .iter()
        .rev()
        .find_map(|entry| match &entry.event {
            SessionEvent::AssistantText { auth_required, .. } => Some(*auth_required),
            _ => None,
        })
        .unwrap_or(false)
}

fn wait_asks_for_sign_in(io: &Io, client: &RpcClient, session: &str) -> bool {
    let deadline = std::time::Instant::now() + SETTLE;
    while std::time::Instant::now() < deadline {
        if asks_for_sign_in(io, client, session) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn logins(sandbox: &Sandbox) -> usize {
    codex_lead_stub::logins(sandbox).len()
}

fn chat_draft(shell: &mut Shell) -> Value {
    lead(&shell.dump())["composer"].clone()
}

fn sign_out(own_home: &Path) {
    std::fs::remove_file(own_home.join("auth.json")).expect("sign the stand-in out");
}

fn type_in_chat(shell: &mut Shell, message: &str) {
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, DIALOG));
    assert!(closed, "the sign-in dialog is still open");
    shell.click("composer:input");
    shell.type_text(message);
    shell.key("enter");
}

fn focus_lead_ask(shell: &mut Shell) {
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            use gpui::Focusable as _;
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
}

fn import_project(io: &Io, client: &RpcClient, sandbox: &Sandbox, repo: &Path) -> String {
    io.handle()
        .block_on(client.import_project(
            sandbox.as_given(repo).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ))
        .expect("import_project")
        .path
}

#[test]
fn gpui_lead_codex_sign_in() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let users = sandbox.home.join(".codex").join("auth.json");
    std::fs::create_dir_all(users.parent().expect("the user's codex home")).expect("make it");
    std::fs::write(&users, USERS_LOGIN).expect("the user's sign-in");
    sandbox.set_env("HYPRLAYER_REFUSE_LEAD_CODEX_LINK", "1");
    let own_home = sandbox.app_data.join("codex-lead-sign-in");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let repo_two = sandbox.fixture_repo("two", &[("README.md", "# two\n")]);
    let mut j = Journey::new("gpui_lead_codex_sign_in", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle()
        .block_on(client.set_lead_harness(project.clone(), Some(Harness::Codex)))
        .expect("set_lead_harness");
    let mut shell = Shell::open(&io, &sandbox);

    j.step("the board's ask field sends to a codex Lead that has no sign-in yet");
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            use gpui::Focusable as _;
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_FIRST");
    shell.key("enter");
    let (asked, d) = shell.wait(LEAD_START, |d| painted(d, ASK_CARD));
    let first = json!({
        "card": asked,
        "retry": painted(&d, "lead-ask-sign-in:retry"),
        "note": painted(&d, "lead-ask-error"),
        "draft": lead(&d)["ask"],
        "session": lead(&d)["session"],
    });
    j.guard(
        "the sign-in card shows in place of the error note, and the message stays",
        first
            == json!({ "card": true, "retry": true, "note": false, "draft": "E2E_FIRST", "session": null }),
        first.clone(),
    );

    j.step("a sign-in that fails keeps the message, and one that lands sends it");
    codex_lead_stub::set_control(&sandbox, "login-fails");
    shell.click("lead-ask-sign-in:sign-in");
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, DIALOG) && logins(&sandbox) == 1);
    shell.key("escape");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, DIALOG));
    let failed = json!({
        "opened": opened,
        "closed": closed,
        "card": painted(&d, ASK_CARD),
        "draft": lead(&d)["ask"],
    });
    codex_lead_stub::clear_control(&sandbox, "login-fails");
    shell.click("lead-ask-sign-in:sign-in");
    let (started, d) = shell.wait(LEAD_START, |d| {
        lead(d)["session"].is_string() && heard(d, 1) && !painted(d, DIALOG)
    });
    let session = text(lead(&d), "/session");
    j.alias(&session, "$LEAD");
    let landed = json!({
        "started": started,
        "dialog": painted(&d, DIALOG),
        "card": painted(&d, ASK_CARD),
        "draft": lead(&d)["ask"],
        "sent": sent(&io, &client, &session, "E2E_FIRST"),
        "logins": logins(&sandbox),
    });
    j.guard(
        "the Lead starts and hears the typed message once",
        failed == json!({ "opened": true, "closed": true, "card": true, "draft": "E2E_FIRST" })
            && landed
                == json!({ "started": true, "dialog": false, "card": false, "draft": "", "sent": 1, "logins": 2 }),
        json!({ "failed": failed, "landed": landed }),
    );

    j.step("the sign-in expires during a turn in the Lead's chat");
    codex_lead_stub::expire_sign_in(&sandbox);
    type_in_chat(&mut shell, "E2E_EXPIRED");
    let (shown, d) = shell.wait(SETTLE, transcript_card);
    let expired = json!({
        "card": shown,
        "settings": settings_button(&d),
        "composerCard": painted(&d, COMPOSER_CARD),
    });
    let id = auth_row(&d).unwrap_or_default();
    shell.click(&format!("auth:{id}:sign-in"));
    let (resumed, d) = shell.wait(LEAD_START, |d| !transcript_card(d) && heard(d, 2));
    let renewed = json!({
        "resumed": resumed,
        "card": transcript_card(&d),
        "logins": logins(&sandbox),
        "sameLead": lead(&d)["session"] == json!(session),
    });
    j.guard(
        "the chat's card signs in to the Lead's own home, and the stopped message runs",
        expired == json!({ "card": true, "settings": false, "composerCard": false })
            && renewed == json!({ "resumed": true, "card": false, "logins": 3, "sameLead": true }),
        json!({ "expired": expired, "renewed": renewed }),
    );

    j.step("the chat's Retry is pressed while the expired sign-in is still gone");
    codex_lead_stub::expire_sign_in(&sandbox);
    type_in_chat(&mut shell, "E2E_RETRIED");
    let (shown, d) = shell.wait(SETTLE, transcript_card);
    sign_out(&own_home);
    let id = auth_row(&d).unwrap_or_default();
    shell.click(&format!("auth:{id}:retry"));
    let (moved, d) = shell.wait(LEAD_START, |d| painted(d, COMPOSER_CARD));
    let retried = json!({
        "shown": shown,
        "composerCard": moved,
        "transcriptCard": transcript_card(&d),
        "draft": lead(&d)["composer"],
    });
    shell.click("composer:lead-sign-in:sign-in");
    let (ran, _) = shell.wait(LEAD_START, |d| !painted(d, COMPOSER_CARD) && heard(d, 3));
    let once = json!({
        "ran": ran,
        "sent": sent(&io, &client, &session, "E2E_RETRIED"),
        "draft": chat_draft(&mut shell),
        "logins": logins(&sandbox),
    });
    j.guard(
        "one card shows, over the composer, and signing in there resends the stopped message once",
        retried
            == json!({ "shown": true, "composerCard": true, "transcriptCard": false, "draft": "" })
            && once == json!({ "ran": true, "sent": 2, "draft": "", "logins": 4 }),
        json!({ "retried": retried, "once": once }),
    );

    j.step("the sign-in is gone when a stopped Lead is messaged from its chat");
    io.handle()
        .block_on(client.kill_session(session.clone()))
        .expect("stop the Lead");
    shell.wait(SETTLE, |d| {
        rows(d).iter().any(|r| r["kind"] == json!("exit"))
    });
    sign_out(&own_home);
    type_in_chat(&mut shell, "E2E_SIGNED_OUT");
    let (refused, d) = shell.wait(LEAD_START, |d| painted(d, COMPOSER_CARD));
    let draft = chat_draft(&mut shell);
    shell.click("composer:lead-sign-in:retry");
    let (still, _) = shell.wait(LEAD_START, |d| painted(d, COMPOSER_CARD));
    let after_retry = chat_draft(&mut shell);
    let out = json!({
        "card": refused,
        "transcriptCard": transcript_card(&d),
        "draft": draft,
        "stillAfterRetry": still,
        "draftAfterRetry": after_retry,
    });
    shell.click("composer:lead-sign-in:sign-in");
    let (sent_after, d) = shell.wait(LEAD_START, |d| !painted(d, COMPOSER_CARD) && heard(d, 4));
    let back = json!({
        "heard": sent_after,
        "sent": sent(&io, &client, &session, "E2E_SIGNED_OUT"),
        "draft": chat_draft(&mut shell),
        "logins": logins(&sandbox),
        "sameLead": lead(&d)["session"] == json!(session),
        "usersKept": std::fs::read_to_string(&users).is_ok_and(|login| login == USERS_LOGIN),
    });
    j.guard(
        "the composer shows the card and keeps the message, which runs once after signing in",
        out == json!({ "card": true, "transcriptCard": false, "draft": "E2E_SIGNED_OUT", "stillAfterRetry": true, "draftAfterRetry": "E2E_SIGNED_OUT" })
            && back
                == json!({ "heard": true, "sent": 1, "draft": "", "logins": 5, "sameLead": true, "usersKept": true }),
        json!({ "out": out, "back": back }),
    );

    j.step("a claude Lead's chat sends after the project moves to codex, which is signed out");
    let set_harness = |harness| {
        io.handle()
            .block_on(client.set_lead_harness(project.clone(), Some(harness)))
            .expect("set_lead_harness")
    };
    set_harness(Harness::Claude);
    let claude = io
        .handle()
        .block_on(client.message_lead(project.clone(), "E2E_CLAUDE".into()))
        .expect("a claude Lead");
    j.alias(&claude, "$CLAUDE_LEAD");
    let (seated, _) = shell.wait(LEAD_START, |d| {
        lead(d)["session"] == json!(claude)
            && lead(d)["busy"] == json!(false)
            && rows(d)
                .iter()
                .any(|r| text(r, "/text").starts_with("counter is"))
    });
    sign_out(&own_home);
    set_harness(Harness::Codex);
    type_in_chat(&mut shell, "E2E_SWITCHED");
    let (refused, d) = shell.wait(LEAD_START, |d| painted(d, COMPOSER_CARD));
    let before = json!({
        "seated": seated,
        "card": refused,
        "draft": lead(&d)["composer"],
        "claudeSits": lead(&d)["session"] == json!(claude),
    });
    shell.click("composer:lead-sign-in:sign-in");
    let (moved, d) = shell.wait(LEAD_START, |d| {
        lead(d)["session"] != json!(claude) && !painted(d, COMPOSER_CARD) && heard(d, 1)
    });
    let successor = text(lead(&d), "/session");
    j.alias(&successor, "$SUCCESSOR");
    let after = json!({
        "moved": moved,
        "sent": [sent(&io, &client, &claude, "E2E_SWITCHED"), sent(&io, &client, &successor, "E2E_SWITCHED")],
        "draft": chat_draft(&mut shell),
        "logins": logins(&sandbox),
    });
    j.guard(
        "the claude Lead stays until the sign-in lands, then the codex Lead gets the message once",
        before
            == json!({ "seated": true, "card": true, "draft": "E2E_SWITCHED", "claudeSits": true })
            && after == json!({ "moved": true, "sent": [0, 1], "draft": "", "logins": 6 }),
        json!({ "before": before, "after": after }),
    );

    j.step(
        "a failed sign-in home lookup stays unknown, never opens user Codex settings, and retries",
    );
    codex_lead_stub::expire_sign_in(&sandbox);
    codex_lead_stub::set_control(&sandbox, "probe-fails");
    type_in_chat(&mut shell, "E2E_PROBE_FAILS");
    let (auth_seen, _) = shell.wait(SETTLE, |d| auth_row(d).is_some());
    let (wrong_settings, d) = shell.wait(Duration::from_secs(2), settings_button);
    let while_down = json!({
        "authSeen": auth_seen,
        "settings": wrong_settings,
        "card": transcript_card(&d),
    });
    codex_lead_stub::clear_control(&sandbox, "probe-fails");
    let (recovered, d) = shell.wait(Duration::from_secs(12), transcript_card);
    let id = auth_row(&d).unwrap_or_default();
    let settings_after = settings_button(&d);
    let logins_before = logins(&sandbox);
    shell.click(&format!("auth:{id}:sign-in"));
    let (resumed, _) = shell.wait(LEAD_START, |d| !transcript_card(d) && heard(d, 2));
    let lookup_recovered = json!({
        "recovered": recovered,
        "settings": settings_after,
        "resumed": resumed,
        "newLogins": logins(&sandbox) - logins_before,
    });
    j.guard(
        "the card waits without showing user Codex settings, then shows the Lead's sign-in and resumes",
        while_down == json!({ "authSeen": true, "settings": false, "card": false })
            && lookup_recovered
                == json!({ "recovered": true, "settings": false, "resumed": true, "newLogins": 1 }),
        json!({ "whileDown": while_down, "recovered": lookup_recovered }),
    );

    j.step(
        "two windows show the card; signing in at one lets the other settle without revoking it",
    );
    let project_two = import_project(&io, &client, &sandbox, &repo_two);
    io.handle()
        .block_on(client.set_lead_harness(project_two.clone(), Some(Harness::Codex)))
        .expect("set_lead_harness two");
    sign_out(&own_home);
    let mut other = Shell::open_as(&io, &sandbox, "w2", |c| c);
    let row_two = format!("projects:{project_two}");
    for win in [&mut shell, &mut other] {
        win.wait(SETTLE, |d| painted(d, &row_two));
        win.click(&row_two);
        win.wait(SETTLE, |d| painted(d, "lead-dock"));
    }
    focus_lead_ask(&mut shell);
    shell.type_text("E2E_WIN_ONE");
    shell.key("enter");
    let (card_one, _) = shell.wait(LEAD_START, |d| painted(d, ASK_CARD));
    focus_lead_ask(&mut other);
    other.type_text("E2E_WIN_TWO");
    other.key("enter");
    let (card_two, _) = other.wait(LEAD_START, |d| painted(d, ASK_CARD));
    let logins_before = logins(&sandbox);
    shell.click("lead-ask-sign-in:sign-in");
    let (started_one, d1) = shell.wait(LEAD_START, |d| {
        lead(d)["session"].is_string() && heard(d, 1) && !painted(d, DIALOG)
    });
    let session_two = text(lead(&d1), "/session");
    j.alias(&session_two, "$LEAD_TWO");
    let logins_after_one = logins(&sandbox) - logins_before;
    other.click("lead-ask-sign-in:sign-in");
    let (settled_two, _) = other.wait(LEAD_START, |d| {
        !painted(d, DIALOG) && !painted(d, ASK_CARD) && lead(d)["ask"] == json!("")
    });
    let (heard_two, _) = other.wait(LEAD_START, |d| heard(d, 2));
    let two_windows = json!({
        "cards": [card_one, card_two],
        "startedOne": started_one,
        "settledTwo": settled_two,
        "heardTwo": heard_two,
        "loginsAfterOne": logins_after_one,
        "loginsAfterTwo": logins(&sandbox) - logins_before,
        "sentOne": sent(&io, &client, &session_two, "E2E_WIN_ONE"),
        "sentTwo": sent(&io, &client, &session_two, "E2E_WIN_TWO"),
    });
    other.quit();
    j.guard(
        "the second window starts no second codex login and sends its kept message once",
        two_windows
            == json!({
                "cards": [true, true],
                "startedOne": true,
                "settledTwo": true,
                "heardTwo": true,
                "loginsAfterOne": 1,
                "loginsAfterTwo": 1,
                "sentOne": 1,
                "sentTwo": 1,
            }),
        two_windows.clone(),
    );

    j.step(
        "an older Lead's stale sign-in card after server restart settles without revoking the newer login",
    );
    shell.click(&row);
    shell.wait(SETTLE, |d| {
        lead(d)["session"] == json!(successor)
            && painted(d, "composer:input")
            && lead(d)["busy"] == json!(false)
    });
    codex_lead_stub::expire_sign_in(&sandbox);
    type_in_chat(&mut shell, "E2E_STALE_A");
    let (card_a, d_a) = shell.wait(SETTLE, transcript_card);
    io.handle()
        .block_on(client.message_lead(project_two.clone(), "E2E_STALE_B".into()))
        .expect("message Lead B to expire");
    let b_asked = wait_asks_for_sign_in(&io, &client, &session_two);
    std::thread::sleep(Duration::from_millis(30));
    let logins_before = logins(&sandbox);
    let id_a = auth_row(&d_a).unwrap_or_default();
    shell.click(&format!("auth:{id_a}:sign-in"));
    let (resumed_a, _) = shell.wait(LEAD_START, |d| !transcript_card(d) && heard(d, 3));
    let logins_after_a = logins(&sandbox) - logins_before;
    let mut other = Shell::open_as(&io, &sandbox, "w3", |c| c);
    other.wait(SETTLE, |d| painted(d, &row_two));
    other.click(&row_two);
    other.wait(SETTLE, |d| {
        painted(d, "lead-dock-expand") || painted(d, "composer:input")
    });
    if painted(&other.dump(), "lead-dock-expand") {
        other.click("lead-dock-expand");
    }
    let (card_b, _) = other.wait(SETTLE, transcript_card);
    let stopped = io.handle().block_on(server.shutdown(&client));
    let (lost, _) = other.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let server = io.handle().block_on(Server::start(&sandbox));
    let _ = other.wait(SETTLE, |d| {
        painted(d, "recovery-retry") || d["connection"]["state"] == "connected"
    });
    if painted(&other.dump(), "recovery-retry") {
        other.click("recovery-retry");
    }
    let (reconnected_b, d_b) = other.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && transcript_card(d)
    });
    let id_b = auth_row(&d_b).unwrap_or_default();
    other.click(&format!("auth:{id_b}:sign-in"));
    let (resumed_b, d_after) = other.wait(LEAD_START, |d| {
        !transcript_card(d) && !painted(d, DIALOG) && heard(d, 3)
    });
    let logins_after_b = logins(&sandbox) - logins_before;
    other.quit();
    let route1 = json!({
        "cardA": card_a,
        "bAsked": b_asked,
        "cardB": card_b,
        "resumedA": resumed_a,
        "stopped": stopped.status.success(),
        "lost": lost,
        "reconnectedB": reconnected_b,
        "resumedB": resumed_b,
        "dialogAfter": painted(&d_after, DIALOG),
        "loginsAfterA": logins_after_a,
        "loginsAfterB": logins_after_b,
    });
    j.guard(
        "pressing an older Lead's sign-in card after restart starts no second codex login and resumes the Lead",
        route1
            == json!({
                "cardA": true,
                "bAsked": true,
                "cardB": true,
                "resumedA": true,
                "stopped": true,
                "lost": true,
                "reconnectedB": true,
                "resumedB": true,
                "dialogAfter": false,
                "loginsAfterA": 1,
                "loginsAfterB": 1,
            }),
        route1.clone(),
    );

    shell.quit();
    drop(server);
    j.finish();
}
