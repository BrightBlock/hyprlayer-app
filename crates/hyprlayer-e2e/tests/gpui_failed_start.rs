use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, codex_lead_stub, goal_stub, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);

fn lead(d: &Value) -> &Value {
    &d["shell"]["lead"]
}

fn lead_composer(d: &Value) -> &Value {
    &lead(d)["view"]["composer"]
}

fn lead_rows(d: &Value) -> &[Value] {
    lead(d)["chat"].as_array().map_or(&[], Vec::as_slice)
}

fn session_rows(d: &Value) -> &[Value] {
    d["session"]["rows"].as_array().map_or(&[], Vec::as_slice)
}

fn exit_cards(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|r| r["kind"] == "exit" && r["text"] == "Failed to start session")
        .collect()
}

fn user_count(rows: &[Value], needle: &str) -> usize {
    rows.iter()
        .filter(|r| r["kind"] == "user" && text(r, "/text").contains(needle))
        .count()
}

fn focus_lead_ask(shell: &mut Shell) {
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            use gpui::Focusable as _;
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
}

fn refresh_binaries(io: &Io, client: &RpcClient) {
    io.handle()
        .block_on(client.redetect_binaries())
        .expect("redetect_binaries");
}

fn disable_tab_titles(io: &Io, client: &RpcClient) {
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    settings.tab_titles.enabled = false;
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
}

fn set_lead_enabled(io: &Io, client: &RpcClient, enabled: bool) {
    let mut settings = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    let mut lead = settings.agent_control.lead();
    lead.enabled = enabled;
    settings.agent_control.lead = Some(lead);
    io.handle()
        .block_on(client.set_app_settings(settings))
        .expect("set_app_settings");
}

fn set_lead_harness(io: &Io, client: &RpcClient, project: &str, harness: Harness) {
    io.handle()
        .block_on(client.set_lead_harness(project.to_string(), Some(harness)))
        .expect("set_lead_harness");
}

fn stored_user_count(io: &Io, client: &RpcClient, session: &str, needle: &str) -> usize {
    io.handle()
        .block_on(client.get_session_log(session.to_string()))
        .expect("get_session_log")
        .iter()
        .filter(|entry| {
            matches!(&entry.event, SessionEvent::UserMessage { text, .. } if text.contains(needle))
        })
        .count()
}

#[test]
fn gpui_failed_start() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if let Ok(out) = std::env::var("HYPRLAYER_CAPTURE_FAILED_START") {
        capture::run(&io, std::path::Path::new(&out));
        return;
    }
    let sandbox = Sandbox::new();
    let claude = goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let codex = codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    codex_lead_stub::write_control(&sandbox, "version", "codex-cli 0.169.0\n");

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("gpui_failed_start", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    disable_tab_titles(&io, &client);
    set_lead_harness(&io, &client, &project, Harness::Codex);

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let (has_project, _) = shell.wait(SETTLE, |d| painted(d, &project_row));
    assert!(has_project, "project row never painted");
    shell.click(&project_row);
    let (ready, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock-input"));
    assert!(ready, "lead dock never painted");

    j.step("a too-old Codex Lead shows one card, plain wording, no prompt-box error, and the message once");
    focus_lead_ask(&mut shell);
    shell.type_text("FIRST_LEAD_MSG");
    shell.key("enter");
    let (failed_once, d) = shell.wait(START, |d| {
        let cards = exit_cards(lead_rows(d));
        cards.len() == 1 && cards[0]["auth"] == json!(true)
    });
    let cards1 = exit_cards(lead_rows(&d));
    let card1_id = cards1.first().map(|c| text(c, "/id")).unwrap_or_default();
    let card1_err = cards1
        .first()
        .map(|c| text(c, "/stderr"))
        .unwrap_or_default();
    let box1_text = text(&d, "/shell/lead/view/composer/text");
    let box1_err = lead_composer(&d)["error"].clone();
    let msg1_count = user_count(lead_rows(&d), "FIRST_LEAD_MSG");
    let has_settings_btn = painted(&d, &format!("auth:{card1_id}:settings"));
    j.guard(
        "one card names Codex 0.169.0 and 0.174.0 plainly, message shows once, box is empty with no error",
        failed_once
            && cards1.len() == 1
            && has_settings_btn
            && card1_err
                == "Codex 0.169.0 is too old for the Lead Engineer. It needs 0.174.0 or later."
            && msg1_count == 1
            && box1_text.is_empty()
            && box1_err.is_null(),
        json!({
            "cards": cards1.len(),
            "settingsBtn": has_settings_btn,
            "stderr": card1_err,
            "msgCount": msg1_count,
            "boxText": box1_text,
            "boxError": box1_err,
        }),
    );

    j.step("a Retry that fails again updates the single card in place with the newest reason and no prompt-box error");
    codex_lead_stub::write_control(&sandbox, "version", "codex-cli 0.168.0\n");
    refresh_binaries(&io, &client);
    let retried = shell.click(&format!("auth:{card1_id}:retry"));
    let (failed_twice, d) = shell.wait(START, |d| {
        let cards = exit_cards(lead_rows(d));
        cards.len() == 1
            && cards[0]["auth"] == json!(true)
            && text(cards[0], "/stderr").contains("0.168.0")
    });
    let cards2 = exit_cards(lead_rows(&d));
    let card2_id = cards2.first().map(|c| text(c, "/id")).unwrap_or_default();
    let card2_err = cards2
        .first()
        .map(|c| text(c, "/stderr"))
        .unwrap_or_default();
    let box2_text = text(&d, "/shell/lead/view/composer/text");
    let box2_err = lead_composer(&d)["error"].clone();
    let msg2_count = user_count(lead_rows(&d), "FIRST_LEAD_MSG");
    j.guard(
        "still one card with the newest 0.168.0 wording, empty box, no error line",
        retried
            && failed_twice
            && cards2.len() == 1
            && card2_err
                == "Codex 0.168.0 is too old for the Lead Engineer. It needs 0.174.0 or later."
            && msg2_count == 1
            && box2_text.is_empty()
            && box2_err.is_null(),
        json!({
            "cards": cards2.len(),
            "stderr": card2_err,
            "msgCount": msg2_count,
            "boxText": box2_text,
            "boxError": box2_err,
        }),
    );

    j.step("unreadable version also shows plain wording on the single card");
    codex_lead_stub::write_control(&sandbox, "version", "not-a-version\n");
    refresh_binaries(&io, &client);
    let retried_unreadable = shell.click(&format!("auth:{card2_id}:retry"));
    let (failed_unreadable, d) = shell.wait(START, |d| {
        let cards = exit_cards(lead_rows(d));
        cards.len() == 1
            && cards[0]["auth"] == json!(true)
            && text(cards[0], "/stderr").contains("Could not read Codex's version")
    });
    let card3_err = exit_cards(lead_rows(&d))
        .first()
        .map(|c| text(c, "/stderr"))
        .unwrap_or_default();
    j.guard(
        "unreadable version updates the one card with plain wording and no box error",
        retried_unreadable
            && failed_unreadable
            && exit_cards(lead_rows(&d)).len() == 1
            && card3_err
                == "Could not read Codex's version for the Lead Engineer. It needs 0.174.0 or later."
            && lead_composer(&d)["error"].is_null(),
        json!({
            "cards": exit_cards(lead_rows(&d)).len(),
            "stderr": card3_err,
            "boxError": lead_composer(&d)["error"],
        }),
    );

    j.step("reopening the app on a chat with three stored failed starts still shows one card");
    let mut shell = shell.reopen(&io, &sandbox);
    let (has_project, _) = shell.wait(SETTLE, |d| painted(d, &project_row));
    assert!(has_project, "project row never painted after reopen");
    shell.click(&project_row);
    shell.wait(SETTLE, |d| {
        painted(d, "lead-dock-header") || painted(d, "lead-dock-expand")
    });
    if !painted(&shell.dump(), "composer:input") {
        shell.click("lead-dock-expand");
    }
    let (reopened, d) = shell.wait(SETTLE, |d| {
        let cards = exit_cards(lead_rows(d));
        cards.len() == 1 && cards[0]["auth"] == json!(true)
    });
    let card_reopen_id = exit_cards(lead_rows(&d))
        .first()
        .map(|c| text(c, "/id"))
        .unwrap_or_default();
    let card_reopen_err = exit_cards(lead_rows(&d))
        .first()
        .map(|c| text(c, "/stderr"))
        .unwrap_or_default();
    j.guard(
        "reopen collapses the three stored SpawnFailed events into one card",
        reopened
            && exit_cards(lead_rows(&d)).len() == 1
            && card_reopen_err
                == "Could not read Codex's version for the Lead Engineer. It needs 0.174.0 or later."
            && user_count(lead_rows(&d), "FIRST_LEAD_MSG") == 1
            && text(&d, "/shell/lead/view/composer/text").is_empty(),
        json!({
            "cards": exit_cards(lead_rows(&d)).len(),
            "stderr": card_reopen_err,
            "msgCount": user_count(lead_rows(&d), "FIRST_LEAD_MSG"),
        }),
    );

    let lead_s1 = text(&d, "/shell/lead/session");
    j.step("sending a second message on a failed start returns it to the box without duplicating it in the log");
    shell.click("composer:input");
    shell.type_text("SECOND_LEAD_MSG");
    shell.key("enter");
    let (second_returned, d) = shell.wait(START, |d| {
        let cards = exit_cards(lead_rows(d));
        cards.len() == 1
            && cards[0]["auth"] == json!(true)
            && text(cards[0], "/id") != card_reopen_id
            && text(d, "/shell/lead/view/composer/text") == "SECOND_LEAD_MSG"
    });
    let card_after_b_id = exit_cards(lead_rows(&d))
        .first()
        .map(|c| text(c, "/id"))
        .unwrap_or_default();
    let s1_first_count = stored_user_count(&io, &client, &lead_s1, "FIRST_LEAD_MSG");
    let s1_second_count = stored_user_count(&io, &client, &lead_s1, "SECOND_LEAD_MSG");
    j.guard(
        "second message returns to the composer box, stays out of S1's log, and keeps one failed-start card",
        second_returned
            && exit_cards(lead_rows(&d)).len() == 1
            && s1_first_count == 1
            && s1_second_count == 0
            && text(&d, "/shell/lead/view/composer/text") == "SECOND_LEAD_MSG"
            && lead_composer(&d)["error"].is_null(),
        json!({
            "cards": exit_cards(lead_rows(&d)).len(),
            "s1First": s1_first_count,
            "s1Second": s1_second_count,
            "boxText": text(&d, "/shell/lead/view/composer/text"),
            "boxError": lead_composer(&d)["error"],
        }),
    );

    j.step("a Retry error that saves no new failed-start card shows on the prompt-box line");
    set_lead_harness(&io, &client, &project, Harness::Claude);
    set_lead_enabled(&io, &client, false);
    let retried_disabled = shell.click(&format!("auth:{card_after_b_id}:retry"));
    let (shown_box_err, d) = shell.wait(Duration::from_secs(10), |d| {
        !lead_composer(d)["error"].is_null()
            && exit_cards(lead_rows(d)).len() == 1
            && text(exit_cards(lead_rows(d))[0], "/id") == card_after_b_id
    });
    let hidden_err_text = lead_composer(&d)["error"].clone();
    j.guard(
        "when Retry fails without adding a newer failed-start item, the prompt-box error line shows it",
        retried_disabled
            && shown_box_err
            && !hidden_err_text.is_null()
            && exit_cards(lead_rows(&d)).len() == 1
            && text(exit_cards(lead_rows(&d))[0], "/id") == card_after_b_id
            && text(&d, "/shell/lead/view/composer/text") == "SECOND_LEAD_MSG",
        json!({
            "cards": exit_cards(lead_rows(&d)).len(),
            "sameCard": exit_cards(lead_rows(&d))
                .first()
                .is_some_and(|c| text(c, "/id") == card_after_b_id),
            "hasBoxError": !hidden_err_text.is_null(),
            "boxText": text(&d, "/shell/lead/view/composer/text"),
        }),
    );

    j.step("switching the Lead engine to Claude and clicking Retry delivers the first message once and keeps the second in the box");
    set_lead_enabled(&io, &client, true);
    let retried_switch = shell.click(&format!("auth:{card_after_b_id}:retry"));
    let (switched, d) = shell.wait(START, |d| {
        lead_rows(d).iter().any(|r| r["kind"] == "assistant") && lead(d)["busy"] == json!(false)
    });
    let lead_session = text(&d, "/shell/lead/session");
    let stored_once = stored_user_count(&io, &client, &lead_session, "FIRST_LEAD_MSG");
    let second_not_auto_sent = stored_user_count(&io, &client, &lead_session, "SECOND_LEAD_MSG");
    let box_kept_second = text(&d, "/shell/lead/view/composer/text");
    let box_err_cleared = lead_composer(&d)["error"].clone();
    shell.click("composer:input");
    shell.key("enter");
    let (second_delivered, d) = shell.wait(START, |d| {
        user_count(lead_rows(d), "SECOND_LEAD_MSG") == 1 && lead(d)["busy"] == json!(false)
    });
    let stored_second_once = stored_user_count(&io, &client, &lead_session, "SECOND_LEAD_MSG");
    j.guard(
        "switching engine and clicking Retry launches Claude, sends FIRST_LEAD_MSG once, keeps SECOND_LEAD_MSG in the box, and sends it once on Enter",
        retried_switch
            && switched
            && !lead_session.is_empty()
            && stored_once == 1
            && second_not_auto_sent == 0
            && box_kept_second == "SECOND_LEAD_MSG"
            && box_err_cleared.is_null()
            && second_delivered
            && stored_second_once == 1
            && text(&d, "/shell/lead/view/composer/text").is_empty()
            && exit_cards(lead_rows(&d)).is_empty(),
        json!({
            "switched": switched,
            "storedOnce": stored_once,
            "secondNotAutoSent": second_not_auto_sent,
            "boxKeptSecond": box_kept_second,
            "boxErrCleared": box_err_cleared,
            "storedSecondOnce": stored_second_once,
            "cards": exit_cards(lead_rows(&d)).len(),
        }),
    );

    j.step("stale_transcript on the Lead shows the Load notice, keeps the draft, and never shows a raw error");
    hyprlayer_desktop::features::session::model::FAIL_SENDS
        .lock()
        .expect("fail_sends")
        .push("stale_transcript_behind");
    shell.click("composer:input");
    shell.type_text("MY_LEAD_DRAFT");
    shell.key("enter");
    let (stale_lead_settled, _) = shell.wait(SETTLE, |d| {
        text(d, "/shell/lead/view/composer/text") == "MY_LEAD_DRAFT"
            && !lead_composer(d)["notice"].is_null()
            && hyprlayer_desktop::features::session::model::FAIL_SENDS
                .lock()
                .is_ok_and(|c| c.is_empty())
    });
    shell.next_frames(3);
    let d = shell.dump();
    j.guard(
        "Lead stale_transcript raises Load notice, keeps draft, and shows no raw error",
        stale_lead_settled
            && text(&d, "/shell/lead/view/composer/text") == "MY_LEAD_DRAFT"
            && !lead_composer(&d)["notice"].is_null()
            && lead_composer(&d)["error"].is_null(),
        json!({
            "draft": text(&d, "/shell/lead/view/composer/text"),
            "notice": lead_composer(&d)["notice"],
            "error": lead_composer(&d)["error"],
        }),
    );

    j.step("ordinary chat failed start collapses retries to one card with no prompt-box error, and stale_transcript shows no raw error");
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| !painted(d, "lead-dock-panel"));
    let ws_view = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Ordinary chat",
    ));
    let ws = text(&ws_view, "/item/id");
    j.alias(&ws, "$WS_ORD");
    let parked = claude.with_extension("off");
    std::fs::rename(&claude, &parked).expect("park claude");
    let ws_row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    let (opened_ws, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.click("composer:input");
    shell.type_text("ORDINARY_FAIL_MSG");
    shell.key("enter");
    let (ord_failed1, d) = shell.wait(START, |d| {
        let cards = exit_cards(session_rows(d));
        cards.len() == 1 && cards[0]["auth"] == json!(true)
    });
    let ord_card1 = exit_cards(session_rows(&d))
        .first()
        .map(|c| text(c, "/id"))
        .unwrap_or_default();
    let ord_err1 = d["session"]["composer"]["error"].clone();
    let ord_box1 = text(&d, "/session/composer/text");
    let ord_retried = shell.click(&format!("auth:{ord_card1}:retry"));
    let (ord_failed2, d) = shell.wait(START, |d| {
        let cards = exit_cards(session_rows(d));
        cards.len() == 1 && cards[0]["auth"] == json!(true) && text(cards[0], "/id") != ord_card1
    });
    let ord_err_line = d["session"]["composer"]["error"].clone();
    std::fs::rename(&parked, &claude).expect("restore claude");
    let ord_card2 = exit_cards(session_rows(&d))
        .first()
        .map(|c| text(c, "/id"))
        .unwrap_or_default();
    let ord_retried_ok = shell.click(&format!("auth:{ord_card2}:retry"));
    let (ord_replied, d) = shell.wait(START, |d| {
        session_rows(d).iter().any(|r| r["kind"] == "assistant")
            && d["session"]["streaming"] == json!(false)
    });
    let ord_sid = text(&d, "/session/id");
    let ord_once = stored_user_count(&io, &client, &ord_sid, "ORDINARY_FAIL_MSG");

    hyprlayer_desktop::features::session::model::FAIL_SENDS
        .lock()
        .expect("fail_sends")
        .push("stale_transcript_behind");
    shell.click("composer:input");
    shell.type_text("MY_NORMAL_DRAFT");
    shell.key("enter");
    let (stale_norm_settled, _) = shell.wait(SETTLE, |d| {
        text(d, "/session/composer/text") == "MY_NORMAL_DRAFT"
            && !d["session"]["composer"]["notice"].is_null()
            && hyprlayer_desktop::features::session::model::FAIL_SENDS
                .lock()
                .is_ok_and(|c| c.is_empty())
    });
    shell.next_frames(3);
    let d = shell.dump();
    let _ = codex;
    j.guard(
        "ordinary chat keeps one failed-start card across retries with no box error, delivers once on recovery, and hides raw stale_transcript error",
        opened_ws
            && ord_failed1
            && ord_err1.is_null()
            && ord_box1.is_empty()
            && ord_retried
            && ord_failed2
            && ord_err_line.is_null()
            && ord_retried_ok
            && ord_replied
            && ord_once == 1
            && stale_norm_settled
            && text(&d, "/session/composer/text") == "MY_NORMAL_DRAFT"
            && !d["session"]["composer"]["notice"].is_null()
            && d["session"]["composer"]["error"].is_null(),
        json!({
            "ordCardsAfterRetry": exit_cards(session_rows(&d)).len(),
            "ordErr1": ord_err1,
            "ordBox1": ord_box1,
            "ordErrLine": ord_err_line,
            "ordOnce": ord_once,
            "staleDraft": text(&d, "/session/composer/text"),
            "staleNotice": d["session"]["composer"]["notice"],
            "staleError": d["session"]["composer"]["error"],
        }),
    );

    j.finish();
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, Entity, HeadlessAppContext, MouseButton, WindowHandle, px, size};
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::Harness;
    use hyprlayer_core::models::AgentControlLevel;
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::agent_stub::set_level;
    use hyprlayer_e2e::desktop::painted;
    use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value, codex_lead_stub, goal_stub, json, text};

    use super::{
        SETTLE, START, disable_tab_titles, exit_cards, lead, lead_composer, lead_rows,
        session_rows, set_lead_harness,
    };

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    struct CaptureShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl CaptureShell {
        fn open(io: &Io, sandbox: &Sandbox) -> Self {
            let proxy_dir = sandbox.root.join("capture-proxy");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join("capture-profile");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = Config {
                setup_gate: false,
                ..Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile")
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(1280.0), px(800.0)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                assert!(Instant::now() < deadline, "capture wait timed out");
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
            self.cx.run_until_parked();
        }

        fn focus_lead_ask(&mut self) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| {
                    if let Some(a) = n.lead_ask(cx) {
                        use gpui::Focusable as _;
                        a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
                    }
                });
            });
            self.cx.run_until_parked();
        }

        fn type_text(&mut self, text: &str) {
            for ch in text.chars() {
                let ks = gpui::Keystroke {
                    key: ch.to_string(),
                    key_char: Some(ch.to_string()),
                    ..Default::default()
                };
                let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(ks, cx)
                });
                self.cx.run_until_parked();
            }
        }

        fn key(&mut self, spec: &'static str) {
            let ks = gpui::Keystroke::parse(spec).expect("valid keystroke");
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_keystroke(ks, cx)
            });
            self.cx.run_until_parked();
        }

        fn set_theme(&mut self, mode: ThemeMode) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.theme = mode, cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save(&mut self, out: &Path, name: &str) {
            self.cx.advance_clock(Duration::from_millis(200));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            std::fs::create_dir_all(out).expect("create screenshot dir");
            image
                .save(out.join(format!("{name}.png")))
                .expect("save screenshot png");
        }
    }

    pub fn run(io: &Io, out: &Path) {
        let sandbox = Sandbox::new();
        let _claude = goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
        let _codex = codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
        codex_lead_stub::write_control(&sandbox, "version", "codex-cli 0.169.0\n");
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new("gpui_failed_start_capture", &sandbox);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
        io.handle()
            .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
        disable_tab_titles(io, &client);
        set_lead_harness(io, &client, &project, Harness::Codex);

        let mut shell = CaptureShell::open(io, &sandbox);
        let project_row = format!("projects:{project}");
        shell.wait(SETTLE, |d| painted(d, &project_row));
        shell.click(&project_row);
        shell.wait(SETTLE, |d| painted(d, "lead-dock-input"));

        shell.focus_lead_ask();
        shell.type_text("Start a quick cleanup pass on the release notes.");
        shell.key("enter");
        let d = shell.wait(START, |d| {
            let cards = exit_cards(lead_rows(d));
            cards.len() == 1 && cards[0]["auth"] == json!(true)
        });
        let card_id = exit_cards(lead_rows(&d))
            .first()
            .map(|c| text(c, "/id"))
            .unwrap_or_default();
        shell.set_theme(ThemeMode::Dark);
        shell.save(out, "failed-start-dark");
        shell.set_theme(ThemeMode::Light);
        shell.save(out, "failed-start-light");

        set_lead_harness(io, &client, &project, Harness::Claude);
        shell.click(&format!("auth:{card_id}:retry"));
        shell.wait(START, |d| {
            lead_rows(d).iter().any(|r| r["kind"] == "assistant") && lead(d)["busy"] == json!(false)
        });

        hyprlayer_desktop::features::session::model::FAIL_SENDS
            .lock()
            .expect("fail_sends")
            .push("stale_transcript_behind");
        shell.click("composer:input");
        shell.type_text("Also check the changelog entry before we cut the tag.");
        shell.key("enter");
        shell.wait(SETTLE, |d| {
            !lead_composer(d)["notice"].is_null()
                && hyprlayer_desktop::features::session::model::FAIL_SENDS
                    .lock()
                    .is_ok_and(|c| c.is_empty())
        });
        shell.set_theme(ThemeMode::Dark);
        shell.save(out, "load-bar-lead-dark");
        shell.set_theme(ThemeMode::Light);
        shell.save(out, "load-bar-lead-light");

        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| !painted(d, "lead-dock-panel"));
        let ws_view = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Release notes",
        ));
        let ws = text(&ws_view, "/item/id");
        let ws_row = format!("workstreams:{ws}");
        shell.wait(SETTLE, |d| painted(d, &ws_row));
        shell.click(&ws_row);
        shell.wait(SETTLE, |d| painted(d, "composer:input"));
        shell.click("composer:input");
        shell.type_text("Summarize the diff for this workstream.");
        shell.key("enter");
        shell.wait(START, |d| {
            session_rows(d).iter().any(|r| r["kind"] == "assistant")
                && d["session"]["streaming"] == json!(false)
        });

        hyprlayer_desktop::features::session::model::FAIL_SENDS
            .lock()
            .expect("fail_sends")
            .push("stale_transcript_behind");
        shell.click("composer:input");
        shell.type_text("Keep the draft here while another device moved ahead.");
        shell.key("enter");
        shell.wait(SETTLE, |d| {
            !d["session"]["composer"]["notice"].is_null()
                && hyprlayer_desktop::features::session::model::FAIL_SENDS
                    .lock()
                    .is_ok_and(|c| c.is_empty())
        });
        shell.set_theme(ThemeMode::Dark);
        shell.save(out, "load-bar-chat-dark");
        shell.set_theme(ThemeMode::Light);
        shell.save(out, "load-bar-chat-light");
    }
}
