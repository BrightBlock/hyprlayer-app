use std::time::Duration;

use hyprlayer_core::{Harness, PermissionMode, Stage};
use hyprlayer_desktop::features::settings::{HarnessTab, Section};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, agy_stub, json, text};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);
const OTHERS_SETTLE: Duration = Duration::from_secs(4);
const NOTE_OPENS: &str = "The user stopped the previous request";

fn settings_page(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]
}

fn qs(d: &Value) -> &Value {
    &d["shell"]["quickSettings"]
}

fn controls(d: &Value) -> &Value {
    &d["shell"]["controls"]
}

fn unstarted_composer_text(d: &Value) -> Option<String> {
    let focused = d["shell"]["tabs"]["focused"].as_u64()?;
    let pane = d["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .find(|p| p["id"].as_u64() == Some(focused))?;
    let active = pane["active"].as_u64()?;
    pane["tabs"]
        .as_array()?
        .iter()
        .find(|t| t["id"].as_u64() == Some(active))
        .and_then(|t| t.pointer("/view/composer/text"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn user_row_id(d: &Value, wanted: &str) -> Option<String> {
    d["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|r| r["kind"] == "user" && r["text"] == json!(wanted))
        .and_then(|r| r["id"].as_str())
        .map(str::to_string)
}

fn fork_message_ids(reqs: &[Value]) -> Vec<String> {
    reqs.iter()
        .filter(|req| req["method"] == "session/fork")
        .filter_map(|req| {
            req.pointer("/params/_meta/jetbrains/air/fork/messageId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

fn goal_view(d: &Value) -> &Value {
    d["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["kind"] == "goal")
        .map_or(&Value::Null, |t| &t["view"])
}

fn menu_rows(d: &Value) -> Vec<String> {
    d["session"]["composer"]["menu"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn queued(d: &Value) -> Vec<(String, bool)> {
    d["session"]["queued"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| (text(m, "/text"), m["clientMessageId"].is_string()))
        .collect()
}

fn count_rows(d: &Value, kind: &str, wanted: &str) -> usize {
    d["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == kind && r["text"] == json!(wanted))
        .count()
}

fn has_row(d: &Value, kind: &str, wanted: &str) -> bool {
    count_rows(d, kind, wanted) > 0
}

fn stop_hung_agy_and_type(shell: &mut Shell, n: &str, typed: &str) {
    let asked = format!("E2E_COMMAND_RUNNING E2E_HANG {n}");
    shell.fill("composer:input", &asked);
    shell.key("enter");
    let (running, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && tail(d, 2).first() == Some(&("user", asked.as_str()))
    });
    assert!(running, "agy runs {asked}");
    shell.click("composer:stop");
    shell.fill("composer:input", typed);
    shell.key("enter");
    let (waits, _) = shell.wait(PAINT, |d| queued(d) == [(typed.to_string(), true)]);
    assert!(waits, "{typed} waits for agy");
}

fn tail(d: &Value, n: usize) -> Vec<(&str, &str)> {
    let rows = d["session"]["rows"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    rows[rows.len().saturating_sub(n)..]
        .iter()
        .map(|r| {
            let field = |key: &str| r[key].as_str().unwrap_or_default();
            (field("kind"), field("text"))
        })
        .collect()
}

fn settings_idle(d: &Value) -> bool {
    d["shell"]["settings"]["store"]["pending"] == json!(0)
        && d["shell"]["settings"]["store"]["sending"] == json!(false)
}

#[test]
fn gpui_antigravity() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    let claude = sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_antigravity", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle().block_on(async {
        client
            .announce_client(
                "e2e".into(),
                "e2e".into(),
                hyprlayer_server::events::TARGETED_EVENTS
                    .map(str::to_string)
                    .to_vec(),
            )
            .await
            .expect("announce_client");
    });
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.tab_titles.enabled = false;
        client
            .set_app_settings(settings)
            .await
            .expect("disable tab titles");
    });
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Agy UI"));
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 2000.0);
    let (connected, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "quick-settings")
    });

    j.step("Settings General, Tools, and Harnesses expose Antigravity");
    shell.nav(|n, _, cx| n.open_settings(Section::General, None, cx));
    let (general_ready, d_general) = shell.wait(SETTLE, |d| {
        painted(d, "settings:general:default-harness:antigravity")
            && d["shell"]["settings"]["store"]["loaded"] == json!(true)
    });
    let has_title_choice = settings_page(&d_general)["titleModelChoices"]
        .as_array()
        .is_some_and(|choices| choices.iter().any(|c| c == "antigravity:gemini-helium"));

    shell.click("settings-nav:binaries");
    let (tools_ready, d_tools) = shell.wait(SETTLE, |d| {
        painted(d, "settings:binaries:agy:locate")
            && settings_page(d)["binaries"]
                .as_array()
                .is_some_and(|list| list.iter().any(|b| b["kind"] == "antigravity"))
    });
    let agy_binary_found = settings_page(&d_tools)["binaries"]
        .as_array()
        .is_some_and(|list| {
            list.iter()
                .any(|b| b["kind"] == "antigravity" && b["label"] == "Found")
        });

    shell.nav(|n, _, cx| n.open_settings(Section::Harnesses, Some(HarnessTab::Antigravity), cx));
    let (harness_ready, d_harness) = shell.wait(SETTLE, |d| {
        let agy = &settings_page(d)["antigravity"];
        painted(d, "settings:harness:antigravity")
            && agy["probe"]["fetching"] == json!(false)
            && agy["probe"]["value"]["signedIn"] == json!(true)
            && painted(d, "settings:harness:antigravity:default-model")
            && painted(d, "settings:harness:antigravity:default-effort")
            && painted(d, "settings:harness:antigravity:models:add")
    });
    let agy_tab = &settings_page(&d_harness)["antigravity"];
    let models_loaded = agy_tab["probe"]["value"]["models"].clone();
    let probe_account = agy_tab["probe"]["value"]["account"].clone();
    let probe_method = agy_tab["probe"]["value"]["method"].clone();
    let auth_details_loaded =
        probe_account == json!("stub@example.com") && probe_method == json!("Google OAuth");
    let commit_pointer = agy_tab["commitShip"] == json!("pointer");

    shell.click("settings:harness:antigravity:models:add");
    let (picker_open, d_picker) = shell.wait(PAINT, |d| {
        painted(d, "settings:harness:antigravity:picker:save")
            && painted(d, "settings:harness:antigravity:picker:model:gemini-4-neon")
            && painted(
                d,
                "settings:harness:antigravity:picker:model:gemini-4-carbon",
            )
            && painted(
                d,
                "settings:harness:antigravity:picker:model:gemini-pro-orchestrator-neon",
            )
    });
    let picker_chosen = settings_page(&d_picker)["antigravity"]["picker"]["chosen"].clone();
    shell.click("settings:harness:antigravity:picker:cancel");
    let (picker_closed, _) = shell.wait(PAINT, |d| {
        !painted(d, "settings:harness:antigravity:picker:save")
    });
    j.guard(
        "General, Tools, and Harnesses › Antigravity load connected stub models and picker",
        connected
            && general_ready
            && has_title_choice
            && tools_ready
            && agy_binary_found
            && harness_ready
            && auth_details_loaded
            && commit_pointer
            && picker_open
            && picker_closed,
        json!({
            "hasTitleChoice": has_title_choice,
            "agyBinaryFound": agy_binary_found,
            "account": probe_account,
            "method": probe_method,
            "models": models_loaded,
            "commitShipBeforeDefault": agy_tab["commitShip"],
            "pickerChosen": picker_chosen,
        }),
    );

    j.step("A check that can't reach Antigravity isn't shown as signed out");
    agy_stub::set_probe_mode(&sandbox, "error");
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    shell.nav(|n, _, cx| n.open_settings(Section::Harnesses, Some(HarnessTab::Antigravity), cx));
    let (unchecked, d_unchecked) = shell.wait(SETTLE, |d| {
        let agy = &settings_page(d)["antigravity"];
        agy["probe"]["fetching"] == json!(false) && agy["probe"]["error"].is_string()
    });
    let mut checked_as = |mode: &str, status: &str| {
        agy_stub::set_probe_mode(&sandbox, mode);
        shell.click("settings:harness:antigravity:refresh");
        let (shown, _) = shell.wait(SETTLE, |d| {
            settings_page(d)["antigravity"]["status"] == json!(status)
        });
        shown
    };
    let signed_out = checked_as("signed_out", "Not signed in");
    let failed_after = checked_as("error", "Couldn't check");
    let back = checked_as("signed_in", "Connected");
    let agy = &settings_page(&d_unchecked)["antigravity"];
    j.guard(
        "the page says it couldn't check and why, and a refresh connects",
        unchecked && agy["status"] == json!("Couldn't check") && signed_out && failed_after && back,
        json!({
            "status": agy["status"],
            "error": agy["probe"]["error"],
            "signedOut": signed_out,
            "failedAfterSignedOut": failed_after,
            "back": back,
        }),
    );

    j.step("Quick Settings harness dropdown lists and selects Antigravity");
    shell.click("quick-settings");
    let (qs_open, _) = shell.wait(PAINT, |d| painted(d, "quick-settings:harness"));
    shell.click("quick-settings:harness");
    let (qs_agy_painted, _) =
        shell.wait(PAINT, |d| painted(d, "quick-settings:harness:antigravity"));
    shell.click("quick-settings:harness:antigravity");
    let (qs_saved, _) = shell.wait(SETTLE, |d| {
        qs(d)["server"]["defaultHarness"] == json!("antigravity") && qs(d)["pending"] == json!(0)
    });
    shell.key("escape");
    let (commit_row, d_commit) = shell.wait(SETTLE, |d| {
        settings_page(d)["antigravity"]["commitShip"] == json!("row")
            && painted(d, "settings:harness:antigravity:commit-model")
            && painted(d, "settings:harness:antigravity:commit-effort")
    });
    shell.click("settings-nav:general");
    let (back_general, _) = shell.wait(PAINT, |d| {
        painted(d, "settings:general:default-harness:claude")
    });
    shell.click("settings:general:default-harness:claude");
    let (reset_claude, _) = shell.wait(SETTLE, |d| {
        settings_idle(d) && settings_page(d)["defaultHarness"] == json!("claude")
    });
    j.guard(
        "Quick Settings selects Antigravity, exposing Commit & Ship row on its Harnesses tab",
        qs_open && qs_agy_painted && qs_saved && commit_row && back_general && reset_claude,
        json!({
            "quickSettingsListed": qs_agy_painted,
            "commitShipAsDefault": settings_page(&d_commit)["antigravity"]["commitShip"],
            "resetToClaude": reset_claude,
        }),
    );

    j.step("Unstarted chat tab picks Antigravity models, toggles effort pill, and starts session");
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let ws_row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    let (chat_ready, _) = shell.wait(SETTLE, |d| {
        painted(d, "status:model") && painted(d, "composer:input")
    });
    shell.click("status:model");
    let (models_listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "status:model:antigravity:gemini-4-neon")
            && painted(d, "status:model:antigravity:gemini-4-carbon")
            && painted(d, "status:model:antigravity:gemini-pro-orchestrator-neon")
    });
    shell.click("status:model:antigravity:gemini-4-neon");
    let (neon_picked, d_neon) = shell.wait(PAINT, |d| {
        controls(d)["harness"] == json!("antigravity")
            && controls(d)["model"]["active"] == json!("antigravity:gemini-4-neon")
            && controls(d)["effort"]["label"] == json!("Default")
    });
    let neon_efforts = controls(&d_neon)["efforts"].clone();

    shell.click("status:model");
    let (orch_menu, _) = shell.wait(PAINT, |d| {
        painted(d, "status:model:antigravity:gemini-pro-orchestrator-neon")
    });
    shell.click("status:model:antigravity:gemini-pro-orchestrator-neon");
    let (orch_picked, d_orch) = shell.wait(PAINT, |d| {
        controls(d)["model"]["active"] == json!("antigravity:gemini-pro-orchestrator-neon")
            && controls(d)["effort"].is_null()
            && !painted(d, "status:effort")
    });

    shell.click("status:model");
    let (carbon_menu, _) = shell.wait(PAINT, |d| {
        painted(d, "status:model:antigravity:gemini-4-carbon")
    });
    shell.click("status:model:antigravity:gemini-4-carbon");
    let (carbon_picked, _) = shell.wait(PAINT, |d| {
        controls(d)["model"]["active"] == json!("antigravity:gemini-4-carbon")
            && painted(d, "status:effort")
    });
    shell.click("status:effort");
    let (effort_menu, _) = shell.wait(PAINT, |d| painted(d, "status:effort:low"));
    shell.click("status:effort:low");
    let (effort_low, d_carbon) = shell.wait(PAINT, |d| {
        controls(d)["effort"] == json!({ "label": "Low", "active": "low" })
    });

    shell.fill("composer:input", "E2E_STREAM");
    shell.click("composer:send");
    let (replied, d_started) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("Streamed reply."))
                })
            })
    });
    j.guard(
        "Unstarted status bar shows Antigravity models, hides effort on Orchestrator, and starts session on Carbon/Low",
        chat_ready
            && models_listed
            && neon_picked
            && orch_menu
            && orch_picked
            && carbon_menu
            && carbon_picked
            && effort_menu
            && effort_low
            && replied,
        json!({
            "neonLabel": controls(&d_neon)["model"]["label"],
            "neonEffort": controls(&d_neon)["effort"],
            "neonEfforts": neon_efforts,
            "orchestratorEffortNull": controls(&d_orch)["effort"].is_null(),
            "carbonEffort": controls(&d_carbon)["effort"],
            "startedHarness": controls(&d_started)["harness"],
        }),
    );

    j.step("Antigravity status bar shows context tokens without percent or popover");
    let (ctx_ready, d_ctx) = shell.wait(SETTLE, |d| {
        painted(d, "status:ctx") && controls(d)["context"] == json!({ "tokens": 1200 })
    });
    let ctx_clicked = shell.click("status:ctx");
    shell.next_frames(2);
    let d_ctx_after = shell.dump();
    let ctx_no_popover =
        controls(&d_ctx_after)["open"].is_null() && !painted(&d_ctx_after, "status:ctx:popover");
    j.guard(
        "Context pill renders tokens-only with no percent and clicking it opens no popover",
        ctx_ready && ctx_clicked && ctx_no_popover,
        json!({
            "ctxPainted": ctx_ready,
            "context": controls(&d_ctx)["context"],
            "openAfterClick": controls(&d_ctx_after)["open"],
            "popoverPainted": painted(&d_ctx_after, "status:ctx:popover"),
        }),
    );

    j.step("Desktop Stop cancels open ask without releasing message waiting behind ask");
    let stop_sid = d_started["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    shell.fill("composer:input", "E2E_CANCEL_WITH_ASK");
    shell.click("composer:send");
    let (ask_open_for_stop, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && !d["session"]["pendingPermission"].is_null()
    });
    shell.fill("composer:input", "queued behind ask");
    shell.key(if hyprlayer_e2e::desktop::mac() {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    let (steer_queued, d_queued) = shell.wait(SETTLE, |d| {
        d["session"]["queued"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r["text"] == json!("queued behind ask")
                    && r["clientMessageId"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty())
            })
        })
    });
    let queued_cmid = d_queued["session"]["queued"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["text"] == json!("queued behind ask"))
        .and_then(|r| r["clientMessageId"].as_str())
        .unwrap_or_default()
        .to_string();
    io.handle()
        .block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
    let stop_clicked = shell.click("composer:stop");
    let (stop_settled, d_stopped) = shell.wait(SETTLE, |d| {
        d["session"]["pendingPermission"].is_null()
            && d["session"]["streaming"] == json!(false)
            && !painted(d, "composer:stop")
            && d["session"]["queued"].as_array().is_some_and(Vec::is_empty)
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|kinds| kinds.contains(&json!("interrupted")))
    });
    let own_stop_quiet = !d_stopped["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|r| r["kind"] == "interrupted");
    let returned_to_composer = d_stopped["session"]["returned"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| r["text"] == json!("queued behind ask")))
        || d_stopped["session"]["composer"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("queued behind ask"));
    let stop_log = io
        .handle()
        .block_on(client.get_session_log(stop_sid.clone()))
        .expect("get_session_log after stop");
    let stop_ask_withdrawn = stop_log.iter().any(|row| {
        matches!(
            &row.event,
            hyprlayer_core::SessionEvent::PermissionResolved {
                withdrawn: true,
                ..
            }
        )
    });
    let stop_cancelled_turn = stop_log.iter().any(|row| {
        matches!(
            &row.event,
            hyprlayer_core::SessionEvent::TurnDone {
                turn_status: Some(status),
                ..
            } if status == "cancelled"
        )
    });
    let stop_queued_declined = !queued_cmid.is_empty()
        && stop_log.iter().any(|row| {
            matches!(
                &row.event,
                hyprlayer_core::SessionEvent::CommandLifecycle {
                    command_uuid,
                    state,
                    ..
                } if command_uuid == &queued_cmid && state == "cancelled"
            )
        });
    let stop_queued_leaked = stop_log.iter().any(|row| match &row.event {
        hyprlayer_core::SessionEvent::UserMessage {
            client_message_id: Some(cmid),
            ..
        } => cmid == &queued_cmid,
        hyprlayer_core::SessionEvent::AssistantText { text, .. } => {
            text.contains("queued behind ask")
        }
        _ => false,
    }) || agy_stub::prompts(&sandbox)
        .iter()
        .any(|t| t.contains("queued behind ask"));
    j.guard(
        "Desktop Stop withdraws the open ask, cancels the turn, and returns the waiting message without sending it",
        ask_open_for_stop
            && steer_queued
            && stop_clicked
            && stop_settled
            && own_stop_quiet
            && stop_ask_withdrawn
            && stop_cancelled_turn
            && stop_queued_declined
            && returned_to_composer
            && !stop_queued_leaked,
        json!({
            "askOpen": ask_open_for_stop,
            "steerQueued": steer_queued,
            "stopClicked": stop_clicked,
            "settled": stop_settled,
            "askWithdrawn": stop_ask_withdrawn,
            "cancelledTurn": stop_cancelled_turn,
            "queuedDeclined": stop_queued_declined,
            "returnedToComposer": returned_to_composer,
            "queuedLeaked": stop_queued_leaked,
        }),
    );

    j.step(
        "Enter joins the running turn beside its command, and a slash command waits for the end",
    );
    let before = agy_stub::prompts(&sandbox).len();
    let sent = || agy_stub::prompts(&sandbox).split_off(before);
    let log_before = io
        .handle()
        .block_on(client.get_session_log(stop_sid.clone()))
        .expect("get_session_log before the command")
        .len();
    shell.fill("composer:input", "E2E_COMMAND_RUNNING");
    shell.key("enter");
    let (command_running, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && sent() == ["E2E_COMMAND_RUNNING"]
    });
    shell.fill("composer:input", "mention limes");
    shell.key("enter");
    let (joined, d_joined) = shell.wait(PAINT, |d| {
        sent().last().is_some_and(|t| t == "mention limes")
            && has_row(d, "user", "mention limes")
            && queued(d).is_empty()
    });
    let still_running = d_joined["session"]["streaming"] == json!(true);
    shell.fill("composer:input", "/compact");
    shell.click("composer:send");
    shell.fill("composer:input", "after compact");
    shell.key("enter");
    shell.fill("composer:input", "");
    shell.key(if hyprlayer_e2e::desktop::mac() {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    let waiting = [
        ("/compact".to_string(), false),
        ("after compact".to_string(), false),
    ];
    let (slash_waits, _) = shell.wait(PAINT, |d| queued(d) == waiting);
    std::thread::sleep(Duration::from_millis(500));
    shell.next_frames(2);
    let d_waiting = shell.dump();
    let sent_mid_turn = sent();
    let slash_held = queued(&d_waiting) == waiting && sent_mid_turn.len() == 2;
    agy_stub::release_command(&sandbox);
    let (compacting, _) = shell.wait(SETTLE, |d| {
        sent().last().is_some_and(|t| t == "/compact") && d["session"]["streaming"] == json!(true)
    });
    std::thread::sleep(Duration::from_millis(500));
    shell.next_frames(2);
    let compact_alone = queued(&shell.dump()) == waiting[1..] && sent().len() == 3;
    agy_stub::release_command(&sandbox);
    let (drained, d_drained) = shell.wait(SETTLE, |d| {
        has_row(d, "assistant", "echo: after compact")
            && d["session"]["streaming"] == json!(false)
            && queued(d).is_empty()
    });
    let answered = has_row(
        &d_drained,
        "assistant",
        "command done, answering: mention limes",
    );
    let command_log: Vec<Value> = io
        .handle()
        .block_on(client.get_session_log(stop_sid.clone()))
        .expect("get_session_log after the command")
        .split_off(log_before)
        .into_iter()
        .filter_map(|row| match row.event {
            hyprlayer_core::SessionEvent::UserMessage { text, .. } => Some(json!({ "user": text })),
            hyprlayer_core::SessionEvent::ToolResult { is_error, .. } => {
                Some(json!({ "commandFailed": is_error }))
            }
            hyprlayer_core::SessionEvent::TurnDone { turn_status, .. } => {
                Some(json!({ "turnDone": turn_status }))
            }
            _ => None,
        })
        .collect();
    j.guard(
        "Enter reaches agy once while its command runs on, and /compact runs alone in its own turn after it",
        command_running
            && joined
            && still_running
            && slash_waits
            && slash_held
            && compacting
            && compact_alone
            && drained
            && answered
            && sent()
                == [
                    "E2E_COMMAND_RUNNING",
                    "mention limes",
                    "/compact",
                    "after compact",
                ],
        json!({
            "stillRunning": still_running,
            "sentMidTurn": sent_mid_turn,
            "compactAlone": compact_alone,
            "sent": sent(),
            "log": command_log,
        }),
    );

    j.step("Stop after Enter leaves the message sent, and the next one runs");
    let before = agy_stub::prompts(&sandbox).len();
    let sent = || agy_stub::prompts(&sandbox).split_off(before);
    shell.fill("composer:input", "E2E_COMMAND_RUNNING again");
    shell.key("enter");
    let (second_running, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && sent() == ["E2E_COMMAND_RUNNING again"]
    });
    shell.fill("composer:input", "stays in the chat");
    shell.key("enter");
    let (sent_row, _) = shell.wait(PAINT, |d| {
        has_row(d, "user", "stays in the chat") && queued(d).is_empty()
    });
    shell.click("composer:stop");
    let (stopped, d_after_stop) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == json!(false) && !painted(d, "composer:stop")
    });
    let reads_as_sent = has_row(&d_after_stop, "user", "stays in the chat")
        && queued(&d_after_stop).is_empty()
        && d_after_stop["session"]["composer"]["text"] == json!("");
    let launches = agy_stub::launches(&sandbox).len();
    shell.fill("composer:input", "E2E_COMMAND_RUNNING after stop");
    shell.key("enter");
    let (next_started, _) =
        shell.wait(SETTLE, |d| painted(d, "composer:stop") && sent().len() == 3);
    let escalation = hyprlayer_desktop::features::session::store::STOP_ESCALATION;
    std::thread::sleep(escalation + Duration::from_secs(1));
    shell.next_frames(2);
    let next_left_alone = shell.dump()["session"]["streaming"] == json!(true)
        && agy_stub::launches(&sandbox).len() == launches;
    agy_stub::release_command(&sandbox);
    let (next_answered, _) = shell.wait(SETTLE, |d| {
        has_row(
            d,
            "assistant",
            "command done, answering: E2E_COMMAND_RUNNING after stop",
        ) && d["session"]["streaming"] == json!(false)
    });
    j.guard(
        "A message sent mid-turn stays in the chat as sent after Stop, and the next message runs past Stop's check",
        second_running
            && sent_row
            && stopped
            && reads_as_sent
            && next_started
            && next_left_alone
            && next_answered
            && sent().len() == 3,
        json!({
            "readsAsSent": reads_as_sent,
            "nextLeftAlone": next_left_alone,
            "nextAnswered": next_answered,
            "sent": sent(),
        }),
    );

    let noted = agy_stub::prompt_blocks(&sandbox).last()
        == Some(&vec![
            agy_stub::STOP_NOTE.to_string(),
            "E2E_COMMAND_RUNNING after stop".to_string(),
        ]);
    let shown = shell.dump().to_string().contains(NOTE_OPENS);
    j.guard(
        "agy gets the note that the request was stopped, and the window shows no word of it",
        noted && !shown,
        json!({ "noted": noted, "shown": shown }),
    );

    j.step("Enter while agy writes leaves the reply whole, above the message and its answer");
    let whole = ("assistant", "One, two, three, four.");
    shell.fill("composer:input", "E2E_WRITING a story");
    shell.key("enter");
    let (writing, _) = shell.wait(SETTLE, |d| tail(d, 1) == [("assistant", "One, tw")]);
    shell.fill("composer:input", "mention figs");
    shell.key("enter");
    let (goes_on, d_writing) =
        shell.wait(SETTLE, |d| tail(d, 1) == [("assistant", "One, two, thr")]);
    let waits = queued(&d_writing) == [("mention figs".to_string(), true)];
    agy_stub::release_writing(&sandbox);
    let (answered, d_answered) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == json!(false) && queued(d).is_empty()
    });
    let rows = tail(&d_answered, 4);
    j.guard(
        "The message waits below the reply agy is writing, then its answer follows it",
        writing
            && goes_on
            && waits
            && answered
            && rows
                == [
                    whole,
                    ("user", "mention figs"),
                    ("thinking", "Now the message."),
                    ("assistant", "steered: mention figs"),
                ],
        json!({ "waits": waits, "rows": rows }),
    );

    j.step("Stop with a message agy has taken in keeps it in the chat, once");
    let before = agy_stub::prompts(&sandbox).len();
    shell.fill("composer:input", "E2E_WRITING another");
    shell.key("enter");
    shell.wait(SETTLE, |d| tail(d, 1) == [("assistant", "One, tw")]);
    shell.fill("composer:input", "mention dates");
    shell.key("enter");
    let (goes_on, _) = shell.wait(SETTLE, |d| tail(d, 1) == [("assistant", "One, two, thr")]);
    shell.click("composer:stop");
    let (stopped, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == json!(false) && queued(d).is_empty()
    });
    std::thread::sleep(Duration::from_millis(500));
    shell.next_frames(2);
    let d_stopped = shell.dump();
    let texts: Vec<(&str, &str)> = tail(&d_stopped, 3)
        .into_iter()
        .filter(|(kind, _)| matches!(*kind, "assistant" | "user"))
        .collect();
    let sent = agy_stub::prompts(&sandbox).split_off(before);
    j.guard(
        "It is neither handed back to the box nor sent again",
        goes_on
            && stopped
            && texts.ends_with(&[("assistant", "One, two, thr"), ("user", "mention dates")])
            && d_stopped["session"]["composer"]["text"] == json!("")
            && sent == ["E2E_WRITING another", "mention dates"],
        json!({ "rows": texts, "composer": d_stopped["session"]["composer"]["text"], "sent": sent }),
    );

    j.step("Stop and type, and another device restarts the chat before agy answers");
    let carried = agy_stub::carried_out(&sandbox).len();
    stop_hung_agy_and_type(&mut shell, "one", "typed before the restart");
    let _other = io
        .handle()
        .block_on(client.restart_session_stream(stop_sid.clone(), None, None, None))
        .expect("another device restarts the chat");
    let reply = "echo: typed before the restart";
    let (answered, _) = shell.wait(SETTLE, |d| {
        has_row(d, "assistant", reply) && d["session"]["streaming"] == json!(false)
    });
    std::thread::sleep(OTHERS_SETTLE);
    shell.next_frames(2);
    let d_restarted = shell.dump();
    let rows = (
        count_rows(&d_restarted, "user", "typed before the restart"),
        count_rows(&d_restarted, "assistant", reply),
    );
    let ran = agy_stub::carried_out(&sandbox).split_off(carried);
    j.guard(
        "The message runs once, and the stopped request does not",
        answered && rows == (1, 1) && queued(&d_restarted).is_empty() && ran.is_empty(),
        json!({ "rows": rows, "stoppedRequestsRun": ran }),
    );

    j.step("Stop and type, and another device ends the chat before agy answers");
    let launches = agy_stub::launches(&sandbox).len();
    stop_hung_agy_and_type(&mut shell, "two", "typed before the end");
    io.handle()
        .block_on(client.kill_session(stop_sid.clone()))
        .expect("another device ends the chat");
    let (ended, _) = shell.wait(SETTLE, |d| d["session"]["state"] == json!("killed"));
    std::thread::sleep(OTHERS_SETTLE);
    shell.next_frames(2);
    let d_ended = shell.dump();
    let live = io
        .handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions")
        .len();
    let waiting = queued(&d_ended);
    let chip_state = d_ended["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|id| id.strip_prefix("queued:0:state:"))
        .map(str::to_string);
    let relaunched = agy_stub::launches(&sandbox).len() - launches;
    j.guard(
        "No new agy starts for it, and the message waits in the chat unsent",
        ended
            && live == 0
            && relaunched == 0
            && waiting == [("typed before the end".to_string(), false)]
            && chip_state.as_deref() == Some("Not delivered, waiting for you"),
        json!({ "live": live, "newLaunches": relaunched, "queued": waiting, "chipState": chip_state }),
    );

    j.step("The person sends again in the ended chat");
    let carried = agy_stub::carried_out(&sandbox).len();
    shell.fill("composer:input", "sent after the end");
    shell.key("enter");
    let sent_rows = |d: &Value| {
        ["typed before the end", "sent after the end"].map(|text| {
            (
                count_rows(d, "user", text),
                count_rows(d, "assistant", &format!("echo: {text}")),
            )
        })
    };
    let (answered, _) = shell.wait(SETTLE, |d| {
        sent_rows(d).iter().all(|rows| rows.1 > 0) && d["session"]["streaming"] == json!(false)
    });
    std::thread::sleep(OTHERS_SETTLE);
    shell.next_frames(2);
    let rows = sent_rows(&shell.dump());
    let ran = agy_stub::carried_out(&sandbox).split_off(carried);
    j.guard(
        "The new agy answers both messages once, and does not run the stopped request",
        answered && rows == [(1, 1); 2] && ran.is_empty(),
        json!({ "rows": rows, "stoppedRequestsRun": ran }),
    );

    j.step("Antigravity transcript shows rewind and slash autocomplete lists /rewind");
    let user_id = d_started["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["kind"] == "user")
        .and_then(|r| r["id"].as_str())
        .unwrap_or_default()
        .to_string();
    let copy_painted = !user_id.is_empty() && painted(&d_started, &format!("row:{user_id}:copy"));
    let rewind_painted =
        !user_id.is_empty() && painted(&d_started, &format!("row:{user_id}:rewind"));

    shell.fill("composer:input", "/");
    let (slash_open, d_slash) = shell.wait(PAINT, |d| {
        d["session"]["composer"]["menu"]["kind"] == json!("Command") && !menu_rows(d).is_empty()
    });
    let slash_rows = menu_rows(&d_slash);
    let expected_builtins = [
        "/clear",
        "/model",
        "/effort",
        "/permissions",
        "/plan",
        "/rewind",
        "/goal",
    ];
    let builtins_present = expected_builtins
        .iter()
        .all(|cmd| slash_rows.iter().any(|r| r == cmd));
    let has_rewind_cmd = slash_rows.iter().any(|r| r == "/rewind");
    shell.clear_field();
    j.guard(
        "Copy and rewind buttons paint, and slash menu lists Antigravity built-ins including /rewind",
        copy_painted && rewind_painted && slash_open && builtins_present && has_rewind_cmd,
        json!({
            "copyPainted": copy_painted,
            "rewindPainted": rewind_painted,
            "builtinsPresent": builtins_present,
            "hasRewindCommand": has_rewind_cmd,
        }),
    );

    j.step("Live status bar updates model, effort, and plan mode in place without relaunch");
    let launches_before = agy_stub::launches(&sandbox).len();
    shell.click("status:model");
    let (live_model_menu, _) = shell.wait(PAINT, |d| {
        painted(d, "status:model:antigravity:gemini-4-neon")
    });
    shell.click("status:model:antigravity:gemini-4-neon");
    let (live_model, _) = shell.wait(SETTLE, |d| {
        controls(d)["model"]
            == json!({ "label": "Gemini Neon", "active": "antigravity:gemini-4-neon" })
    });

    shell.click("status:effort");
    let (live_effort_menu, _) = shell.wait(PAINT, |d| painted(d, "status:effort:high"));
    shell.click("status:effort:high");
    let (live_effort, _) = shell.wait(SETTLE, |d| {
        controls(d)["effort"] == json!({ "label": "High", "active": "high" })
    });

    shell.click("status:permission");
    let (live_perm_menu, _) = shell.wait(PAINT, |d| painted(d, "status:permission:plan"));
    shell.click("status:permission:plan");
    let (live_plan, d_live) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == json!("plan")
    });
    let confirm_shown = painted(&d_live, "status:confirm");

    shell.fill("composer:input", "E2E_STATE");
    shell.click("composer:send");
    let (state_replied, d_state) = shell.wait(SETTLE, |d| {
        d["session"]["rows"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r["kind"] == "assistant"
                    && r["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("model=gemini-4-neon effort=high mode=plan"))
            })
        })
    });
    let launches_after = agy_stub::launches(&sandbox).len();
    let state_line = d_state["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|r| r["kind"] == "assistant")
        .and_then(|r| r["text"].as_str())
        .map(str::to_string);
    j.guard(
        "Model, effort, and plan mode apply live with no restart confirm dialog or relaunch",
        live_model_menu
            && live_model
            && live_effort_menu
            && live_effort
            && live_perm_menu
            && live_plan
            && !confirm_shown
            && state_replied
            && launches_after == launches_before,
        json!({
            "model": controls(&d_live)["model"],
            "effort": controls(&d_live)["effort"],
            "permission": controls(&d_live)["permission"],
            "confirmShown": confirm_shown,
            "relaunched": launches_after != launches_before,
            "liveState": state_line,
        }),
    );

    j.step("Clear keeps mid-chat permission mode picks for Antigravity and Claude");
    let agy_session_before = d_state["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let agy_clear_clicked = shell.click("composer:clear");
    let (agy_confirm_shown, _) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let agy_confirmed = !agy_confirm_shown || shell.click("clear-context-confirm");
    let (agy_unbound, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && painted(d, "composer:input")
            && controls(d)["permission"]["mode"] == json!("plan")
    });
    shell.fill("composer:input", "after clear agy");
    shell.click("composer:send");
    let (agy_restarted, d_agy_restarted) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != agy_session_before)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("echo: after clear agy"))
                })
            })
    });
    let agy_session_after = d_agy_restarted["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let agy_after_mode = io
        .handle()
        .block_on(client.list_sessions(ws.clone()))
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.id == agy_session_after && r.harness == Harness::Antigravity)
        })
        .and_then(|r| r.requested_permission_mode);
    let agy_status_plan = controls(&d_agy_restarted)["permission"]["mode"] == json!("plan");

    sandbox.restage_script(&claude, hyprlayer_e2e::claude_stubs::PLAN_MODE);
    let pane = d_agy_restarted["shell"]["tabs"]["focused"]
        .as_u64()
        .unwrap_or(1);
    let claude_tab_opened = shell.click(&format!("tab-new:{pane}"))
        && shell
            .wait(SETTLE, |d| {
                d["session"].is_null()
                    && painted(d, "composer:input")
                    && controls(d)["harness"] == json!("claude")
            })
            .0;
    shell.fill("composer:input", "hello claude");
    shell.click("composer:send");
    let (claude_started, d_claude_started) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && controls(d)["harness"] == json!("claude")
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("E2E_REPLY_1"))
                })
            })
    });
    let claude_session_before = d_claude_started["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    shell.click("status:permission");
    let (claude_perm_menu, _) = shell.wait(PAINT, |d| painted(d, "status:permission:acceptEdits"));
    shell.click("status:permission:acceptEdits");
    let (claude_accept_edits, _) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == json!("acceptEdits")
    });

    let claude_clear_clicked = shell.click("composer:clear");
    let (claude_confirm_shown, _) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let claude_confirmed = !claude_confirm_shown || shell.click("clear-context-confirm");
    let (claude_unbound, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && painted(d, "composer:input")
            && controls(d)["permission"]["mode"] == json!("acceptEdits")
    });
    shell.fill("composer:input", "after clear claude");
    shell.click("composer:send");
    let (claude_restarted, d_claude_restarted) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != claude_session_before)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("E2E_REPLY_1"))
                })
            })
    });
    let claude_session_after = d_claude_restarted["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let claude_after_mode = io
        .handle()
        .block_on(client.list_sessions(ws.clone()))
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.id == claude_session_after && r.harness == Harness::Claude)
        })
        .and_then(|r| r.requested_permission_mode);
    let claude_status_accept_edits =
        controls(&d_claude_restarted)["permission"]["mode"] == json!("acceptEdits");
    j.guard(
        "Clear preserves mid-chat permission mode picks on relaunch for Antigravity and Claude",
        agy_clear_clicked
            && agy_confirmed
            && agy_unbound
            && agy_restarted
            && agy_after_mode == Some(PermissionMode::Plan)
            && agy_status_plan
            && claude_tab_opened
            && claude_started
            && claude_perm_menu
            && claude_accept_edits
            && claude_clear_clicked
            && claude_confirmed
            && claude_unbound
            && claude_restarted
            && claude_after_mode == Some(PermissionMode::AcceptEdits)
            && claude_status_accept_edits,
        json!({
            "antigravityAfterClearMode": agy_after_mode,
            "antigravityStatusPlan": agy_status_plan,
            "claudeAfterClearMode": claude_after_mode,
            "claudeStatusAcceptEdits": claude_status_accept_edits,
        }),
    );

    j.step("Clear starts the next chat in the default plan mode after the agent leaves plan mode");
    let plan_by_default = |on: bool| {
        io.handle().block_on(async {
            let mut settings = client.get_app_settings().await.expect("get_app_settings");
            settings.providers.claude.default_plan_mode = on;
            client
                .set_app_settings(settings)
                .await
                .expect("set plan mode by default");
        });
    };
    let mode_shows = |shell: &mut Shell, mode: &str| {
        shell.nav(|n, _, cx| n.services.settings.update(cx, |s, cx| s.refresh(cx)));
        shell
            .wait(SETTLE, |d| controls(d)["permission"]["mode"] == json!(mode))
            .0
    };
    plan_by_default(true);
    let plan_tab = shell.click(&format!("tab-new:{pane}"))
        && shell
            .wait(SETTLE, |d| {
                d["session"].is_null() && painted(d, "composer:input")
            })
            .0;
    let opens_in_plan = mode_shows(&mut shell, "plan");
    shell.fill("composer:input", "EXIT_PLAN now");
    shell.click("composer:send");
    let (plan_asked, d_asked) = shell.wait(SETTLE, |d| {
        d["session"]["pendingPermission"]["toolName"] == json!("ExitPlanMode")
    });
    let planned_id = d_asked["session"]["id"].clone();
    let planned_mode = controls(&d_asked)["permission"]["mode"].clone();
    let request = text(&d_asked, "/session/pendingPermission/requestId");
    let plan_approved = shell.click(&format!("permission:{request}:allow"));
    let (plan_left, d_left) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == json!("default")
            && !painted(d, "composer:stop")
            && d["session"]["pendingPermission"].is_null()
    });
    shell.click("composer:clear");
    let (plan_confirm, _) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let plan_confirmed = plan_confirm && shell.click("clear-context-confirm");
    let (plan_unbound, d_plan_unbound) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && painted(d, "composer:input")
            && !painted(d, "clear-context-confirm")
    });
    let next_mode = controls(&d_plan_unbound)["permission"]["mode"].clone();
    plan_by_default(false);
    let follows_setting = mode_shows(&mut shell, "default");
    plan_by_default(true);
    let plans_again = mode_shows(&mut shell, "plan");
    shell.fill("composer:input", "after the plan");
    shell.click("composer:send");
    let (plan_restarted, d_next) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached") && d["session"]["id"] != planned_id
    });
    let next_id = text(&d_next, "/session/id");
    let next_asked = io
        .handle()
        .block_on(client.list_sessions(ws.clone()))
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == next_id))
        .and_then(|r| r.requested_permission_mode);
    plan_by_default(false);
    j.guard(
        "with plan mode the default and nothing picked, the chat after an approved plan starts in plan mode",
        plan_tab
            && opens_in_plan
            && plan_asked
            && planned_mode == json!("plan")
            && plan_approved
            && plan_left
            && plan_confirmed
            && plan_unbound
            && next_mode == json!("plan")
            && follows_setting
            && plans_again
            && plan_restarted
            && next_asked == Some(PermissionMode::Plan),
        json!({
            "planned": planned_mode,
            "afterApproval": controls(&d_left)["permission"]["mode"],
            "afterClear": next_mode,
            "followsTheSetting": follows_setting,
            "nextChatAsked": next_asked,
        }),
    );

    j.step("Clear keeps model, effort and permission mode for adopted Antigravity and Claude sessions opened from the sessions list");
    const MODEL_ECHO_CLAUDE: &str = r##"#!/bin/sh
sid=""
model=""
effort=""
mode=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) sid="$2"; shift 2 ;;
    --model) model="$2"; shift 2 ;;
    --effort) effort="$2"; shift 2 ;;
    --permission-mode) mode="$2"; shift 2 ;;
    *) shift ;;
  esac
done
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"%s","permissionMode":"%s","tools":[]}\n' "$sid" "${model:-claude-e2e}" "$mode"
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_ADOPTED_CLAUDE model=%s effort=%s mode=%s"}]},"session_id":"%s"}\n' "$model" "$effort" "$mode" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":11,"output_tokens":4}}\n' "$sid" "$turn"
done
"##;
    sandbox.restage_script(&claude, MODEL_ECHO_CLAUDE);
    let adopted_agy_id = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "adopted agy start".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Antigravity),
                    model: Some("gemini-4-carbon".into()),
                    effort: Some("low".into()),
                    permission_mode: Some(PermissionMode::Plan),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start adopted agy");
        client
            .launch_and_converse(session.id.clone())
            .await
            .expect("launch adopted agy");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    let adopted_claude_id = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "adopted claude start".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    model: Some("haiku".into()),
                    effort: Some("low".into()),
                    permission_mode: Some(PermissionMode::AcceptEdits),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start adopted claude");
        client
            .launch_and_converse(session.id.clone())
            .await
            .expect("launch adopted claude");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    j.alias(&adopted_agy_id, "$ADOPTED_AGY");
    j.alias(&adopted_claude_id, "$ADOPTED_CLAUDE");

    let open_from_sessions = |shell: &mut Shell, sid: &str| {
        let row = format!("sessions:{sid}");
        let opened = shell.click("status-sessions")
            && shell.wait(SETTLE, |d| painted(d, &row)).0
            && shell.click(&row);
        let (attached, d) = shell.wait(SETTLE, |d| {
            d["session"]["id"] == json!(sid) && d["session"]["link"] == json!("attached")
        });
        (opened && attached, d)
    };
    let (agy_adopted_open, _) = open_from_sessions(&mut shell, &adopted_agy_id);
    let (agy_adopted_controls, _) = shell.wait(SETTLE, |d| {
        controls(d)["harness"] == json!("antigravity")
            && controls(d)["model"]["active"] == json!("antigravity:gemini-4-carbon")
            && controls(d)["effort"]["active"] == json!("low")
            && controls(d)["permission"]["mode"] == json!("plan")
    });
    shell.fill("composer:input", "/clear");
    shell.click("composer:send");
    let (agy_adopted_confirm, _) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let agy_adopted_confirmed = !agy_adopted_confirm || shell.click("clear-context-confirm");
    let (agy_adopted_unbound, d_agy_unbound) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    let agy_unbound_kept = controls(&d_agy_unbound)["harness"] == json!("antigravity")
        && controls(&d_agy_unbound)["model"]["active"] == json!("antigravity:gemini-4-carbon")
        && controls(&d_agy_unbound)["effort"]["active"] == json!("low")
        && controls(&d_agy_unbound)["permission"]["mode"] == json!("plan");
    shell.fill("composer:input", "after adopted clear agy");
    shell.click("composer:send");
    let (agy_adopted_restarted, d_agy_adopted_after) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != adopted_agy_id)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("echo: after adopted clear agy"))
                })
            })
    });
    let agy_adopted_after_id = text(&d_agy_adopted_after, "/session/id");
    let agy_adopted_after_row = io
        .handle()
        .block_on(client.list_sessions(ws.clone()))
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == agy_adopted_after_id));

    let (claude_adopted_open, _) = open_from_sessions(&mut shell, &adopted_claude_id);
    let (claude_adopted_controls, _) = shell.wait(SETTLE, |d| {
        controls(d)["harness"] == json!("claude")
            && controls(d)["model"]["active"] == json!("claude:haiku")
            && controls(d)["effort"]["active"] == json!("low")
            && controls(d)["permission"]["mode"] == json!("acceptEdits")
    });
    shell.fill("composer:input", "/clear");
    shell.click("composer:send");
    let (claude_adopted_confirm, _) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let claude_adopted_confirmed = !claude_adopted_confirm || shell.click("clear-context-confirm");
    let (claude_adopted_unbound, d_claude_unbound) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    let claude_unbound_kept = controls(&d_claude_unbound)["harness"] == json!("claude")
        && controls(&d_claude_unbound)["model"]["active"] == json!("claude:haiku")
        && controls(&d_claude_unbound)["effort"]["active"] == json!("low")
        && controls(&d_claude_unbound)["permission"]["mode"] == json!("acceptEdits");
    shell.fill("composer:input", "after adopted clear claude");
    shell.click("composer:send");
    let (claude_adopted_restarted, d_claude_adopted_after) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != adopted_claude_id)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("E2E_ADOPTED_CLAUDE"))
                })
            })
    });
    let claude_adopted_after_id = text(&d_claude_adopted_after, "/session/id");
    let claude_adopted_after_row = io
        .handle()
        .block_on(client.list_sessions(ws.clone()))
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == claude_adopted_after_id));
    j.guard(
        "/clear on adopted Antigravity and Claude chats keeps model, effort and permission mode",
        agy_adopted_open
            && agy_adopted_controls
            && agy_adopted_confirmed
            && agy_adopted_unbound
            && agy_unbound_kept
            && agy_adopted_restarted
            && agy_adopted_after_row.as_ref().is_some_and(|r| {
                r.harness == Harness::Antigravity
                    && r.model.as_deref() == Some("gemini-4-carbon")
                    && r.effort.as_deref() == Some("low")
                    && r.requested_permission_mode == Some(PermissionMode::Plan)
            })
            && claude_adopted_open
            && claude_adopted_controls
            && claude_adopted_confirmed
            && claude_adopted_unbound
            && claude_unbound_kept
            && claude_adopted_restarted
            && claude_adopted_after_row.as_ref().is_some_and(|r| {
                r.harness == Harness::Claude
                    && r.model.as_deref() == Some("haiku")
                    && r.effort.as_deref() == Some("low")
                    && r.requested_permission_mode == Some(PermissionMode::AcceptEdits)
            }),
        json!({
            "agyUnboundKept": agy_unbound_kept,
            "agyAfter": agy_adopted_after_row.as_ref().map(|r| json!({
                "harness": r.harness.as_str(),
                "model": r.model,
                "effort": r.effort,
                "permission": r.requested_permission_mode,
            })),
            "claudeUnboundKept": claude_unbound_kept,
            "claudeAfter": claude_adopted_after_row.as_ref().map(|r| json!({
                "harness": r.harness.as_str(),
                "model": r.model,
                "effort": r.effort,
                "permission": r.requested_permission_mode,
            })),
        }),
    );

    j.step("Clear Context's shortcut clears an ended and a live chat while focus is outside it");
    let leave_chat = |shell: &mut Shell| {
        shell.chord("search.open");
        let (opened, _) = shell.wait(PAINT, |d| d["shell"]["overlay"]["kind"] == json!("search"));
        shell.key("escape");
        let (closed, _) = shell.wait(PAINT, |d| d["shell"]["overlay"].is_null());
        opened && closed
    };
    io.handle()
        .block_on(client.kill_session(claude_adopted_after_id.clone()))
        .expect("stop the chat");
    let (ended, _) = shell.wait(SETTLE, |d| d["session"]["live"] == json!(false));
    let left_ended = leave_chat(&mut shell);
    shell.chord("session.clear");
    let (ended_cleared, d_ended_cleared) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    let ended_asked = painted(&d_ended_cleared, "clear-context-confirm");
    let ended_model = controls(&d_ended_cleared)["model"]["active"].clone();
    shell.fill("composer:input", "after the shortcut");
    shell.click("composer:send");
    let (live, d_live_again) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached") && d["session"]["live"] == json!(true)
    });
    let live_id = d_live_again["session"]["id"].clone();
    let left_live = leave_chat(&mut shell);
    shell.chord("session.clear");
    let (live_asked, d_live_asked) = shell.wait(PAINT, |d| painted(d, "clear-context-confirm"));
    let live_kept = d_live_asked["session"]["id"] == live_id;
    let live_confirmed = shell.click("clear-context-confirm");
    let (live_cleared, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && painted(d, "composer:input")
            && !painted(d, "clear-context-confirm")
    });
    shell.fill("composer:input", "after the second shortcut");
    shell.click("composer:send");
    let (restarted, _) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["live"] == json!(true)
            && d["session"]["id"] != live_id
    });
    j.guard(
        "from outside the chat the shortcut clears an ended chat at once, and a live one once confirmed",
        ended
            && left_ended
            && ended_cleared
            && !ended_asked
            && ended_model == json!("claude:haiku")
            && live
            && left_live
            && live_asked
            && live_kept
            && live_confirmed
            && live_cleared
            && restarted,
        json!({
            "leftChat": left_ended && left_live,
            "endedCleared": ended_cleared,
            "endedAsked": ended_asked,
            "endedModel": ended_model,
            "liveAsked": live_asked,
            "liveKept": live_kept,
            "liveCleared": live_cleared,
            "restarted": restarted,
        }),
    );

    j.step("Clicking Rewind to here in an Antigravity chat forks, restores the draft, and shows no warning");
    let rewind_tab = shell.click(&format!("tab-new:{pane}"))
        && shell
            .wait(SETTLE, |d| {
                d["session"].is_null() && painted(d, "composer:input") && painted(d, "status:model")
            })
            .0;
    shell.click("status:model");
    let (rw_model_menu, _) = shell.wait(PAINT, |d| {
        painted(d, "status:model:antigravity:gemini-4-neon")
    });
    shell.click("status:model:antigravity:gemini-4-neon");
    let (rw_model_picked, _) = shell.wait(PAINT, |d| {
        controls(d)["harness"] == json!("antigravity")
            && controls(d)["model"]["active"] == json!("antigravity:gemini-4-neon")
    });
    let send_and_wait = |shell: &mut Shell, prompt: &str, reply: &str| {
        shell.fill("composer:input", prompt);
        shell.click("composer:send");
        shell.wait(SETTLE, |d| {
            d["session"]["link"] == json!("attached")
                && d["session"]["streaming"] == json!(false)
                && has_row(d, "assistant", reply)
        })
    };
    let (t1_ok, _) = send_and_wait(&mut shell, "ALPHA kept", "echo: ALPHA kept");
    let (t2_ok, _) = send_and_wait(&mut shell, "BRAVO rewound", "echo: BRAVO rewound");
    let (t3_ok, d_three) = send_and_wait(&mut shell, "CHARLIE gone", "echo: CHARLIE gone");
    let rewind_sid = text(&d_three, "/session/id");
    let reqs_before_click = agy_stub::requests(&sandbox).len();
    let bravo_id = user_row_id(&d_three, "BRAVO rewound").unwrap_or_default();
    let bravo_hovered = !bravo_id.is_empty() && shell.hover(&format!("row:{bravo_id}"));
    let bravo_clicked = !bravo_id.is_empty() && shell.click(&format!("row:{bravo_id}:rewind"));
    let (click_rewound, d_after_click) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && d["session"]["phase"] == json!("inSync")
            && has_row(d, "user", "ALPHA kept")
            && !has_row(d, "user", "BRAVO rewound")
            && !has_row(d, "user", "CHARLIE gone")
            && d["session"]["composer"]["text"] == json!("BRAVO rewound")
    });
    let click_toast = d_after_click["shell"]["toast"]["message"].clone();
    let click_forks = fork_message_ids(&agy_stub::requests(&sandbox).split_off(reqs_before_click));
    shell.fill("composer:input", "E2E_RECALL");
    shell.click("composer:send");
    let (recalled_done, d_recalled) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.starts_with("earlier=["))
                })
            })
    });
    let recalled_reply = d_recalled["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|r| r["kind"] == "assistant")
        .and_then(|r| r["text"].as_str())
        .unwrap_or_default()
        .to_string();
    let recalled_ok = recalled_done
        && recalled_reply.contains("ALPHA kept")
        && !recalled_reply.contains("BRAVO")
        && !recalled_reply.contains("CHARLIE");
    j.guard(
        "Clicking the rewind button removes the turns, restores the prompt as draft, forks after the kept reply with no warning, and the agent forgets the removed turns",
        rewind_tab
            && rw_model_menu
            && rw_model_picked
            && t1_ok
            && t2_ok
            && t3_ok
            && bravo_hovered
            && bravo_clicked
            && click_rewound
            && click_toast.is_null()
            && click_forks == ["step-0"]
            && recalled_ok,
        json!({
            "draft": d_after_click["session"]["composer"]["text"],
            "toast": click_toast,
            "forkAfter": click_forks,
            "agentForgotRemoved": recalled_ok,
        }),
    );

    j.step("/rewind in an Antigravity chat rewinds the newest prompt and forks cleanly");
    let reqs_before_cmd = agy_stub::requests(&sandbox).len();
    shell.fill("composer:input", "/rewind");
    shell.click("composer:send");
    let (cmd_rewound, d_after_cmd) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && d["session"]["phase"] == json!("inSync")
            && has_row(d, "user", "ALPHA kept")
            && !has_row(d, "user", "E2E_RECALL")
            && d["session"]["composer"]["text"] == json!("E2E_RECALL")
    });
    let cmd_toast = d_after_cmd["shell"]["toast"]["message"].clone();
    let cmd_forks = fork_message_ids(&agy_stub::requests(&sandbox).split_off(reqs_before_cmd));
    j.guard(
        "/rewind cuts the newest turn, restores its text as draft, forks after the kept reply, and shows no warning",
        cmd_rewound && cmd_toast.is_null() && cmd_forks == ["step-0"],
        json!({
            "draft": d_after_cmd["session"]["composer"]["text"],
            "toast": cmd_toast,
            "forkAfter": cmd_forks,
        }),
    );

    j.step("Rewinding while Antigravity is working cuts the chat and stops the running turn");
    let (before_busy_ok, _) =
        send_and_wait(&mut shell, "BRAVO before busy", "echo: BRAVO before busy");
    shell.fill("composer:input", "E2E_COMMAND_RUNNING busy turn");
    shell.click("composer:send");
    let (busy_running, d_busy) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && has_row(d, "user", "E2E_COMMAND_RUNNING busy turn")
    });
    let busy_id = user_row_id(&d_busy, "E2E_COMMAND_RUNNING busy turn").unwrap_or_default();
    let busy_clicked = !busy_id.is_empty()
        && shell.hover(&format!("row:{busy_id}"))
        && shell.click(&format!("row:{busy_id}:rewind"));
    let (busy_rewound, d_after_busy) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && !painted(d, "composer:stop")
            && has_row(d, "user", "BRAVO before busy")
            && !has_row(d, "user", "E2E_COMMAND_RUNNING busy turn")
            && d["session"]["composer"]["text"] == json!("E2E_COMMAND_RUNNING busy turn")
    });
    let busy_toast = d_after_busy["shell"]["toast"]["message"].clone();
    if painted(&d_after_busy, "toast:dismiss") {
        shell.click("toast:dismiss");
        shell.wait(PAINT, |d| d["shell"]["toast"].is_null());
    }
    j.guard(
        "Rewinding during a running turn stops it, removes it from the chat, and puts its prompt back in the composer",
        before_busy_ok && busy_running && busy_clicked && busy_rewound,
        json!({
            "draft": d_after_busy["session"]["composer"]["text"],
            "toast": busy_toast,
        }),
    );

    j.step("Rewinding an Antigravity chat whose conversation length disagrees shows the transcript-only notice");
    shell.fill("composer:input", "E2E_COMMAND_RUNNING mismatch base");
    shell.click("composer:send");
    let (mm_running, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:stop") && has_row(d, "user", "E2E_COMMAND_RUNNING mismatch base")
    });
    shell.fill("composer:input", "joined mid-turn");
    shell.key("enter");
    let (mm_joined, _) = shell.wait(PAINT, |d| has_row(d, "user", "joined mid-turn"));
    agy_stub::release_command(&sandbox);
    let (mm_idle, d_mm) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == json!(false)
            && has_row(d, "assistant", "command done, answering: joined mid-turn")
    });
    let reqs_before_mm = agy_stub::requests(&sandbox).len();
    let mm_target = user_row_id(&d_mm, "BRAVO before busy").unwrap_or_default();
    let mm_clicked = !mm_target.is_empty()
        && shell.hover(&format!("row:{mm_target}"))
        && shell.click(&format!("row:{mm_target}:rewind"));
    let (mm_rewound, d_after_mm) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && has_row(d, "user", "ALPHA kept")
            && !has_row(d, "user", "BRAVO before busy")
            && d["session"]["composer"]["text"] == json!("BRAVO before busy")
            && d["shell"]["toast"]["message"] == json!("Rewound the transcript only")
    });
    let mm_toast = d_after_mm["shell"]["toast"].clone();
    let mm_forks = fork_message_ids(&agy_stub::requests(&sandbox).split_off(reqs_before_mm));
    if painted(&d_after_mm, "toast:dismiss") {
        shell.click("toast:dismiss");
        shell.wait(PAINT, |d| d["shell"]["toast"].is_null());
    }
    j.guard(
        "When Antigravity's replayed turn count disagrees with the chat, no fork is sent and the transcript-only warn toast shows",
        mm_running
            && mm_joined
            && mm_idle
            && mm_clicked
            && mm_rewound
            && mm_toast["tone"] == json!("warn")
            && mm_forks.is_empty(),
        json!({
            "toast": mm_toast["message"],
            "tone": mm_toast["tone"],
            "forkAfter": mm_forks,
        }),
    );

    j.step("Rewinding to the first message resets the Antigravity tab with the prompt as draft");
    let first_id = user_row_id(&d_after_mm, "ALPHA kept").unwrap_or_default();
    let first_clicked = !first_id.is_empty()
        && shell.hover(&format!("row:{first_id}"))
        && shell.click(&format!("row:{first_id}:rewind"));
    let (first_reset, d_first_reset) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && painted(d, "composer:input")
            && controls(d)["harness"] == json!("antigravity")
            && unstarted_composer_text(d).as_deref() == Some("ALPHA kept")
    });
    let first_toast = d_first_reset["shell"]["toast"]["message"].clone();
    shell.click("composer:send");
    let (first_restarted, d_first_new) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["streaming"] == json!(false)
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != rewind_sid)
            && has_row(d, "assistant", "echo: ALPHA kept")
    });
    let (first_clean, _) = send_and_wait(&mut shell, "E2E_RECALL", "earlier=[ALPHA kept]");
    j.guard(
        "Rewinding the first message unbinds the tab with the prompt in the composer, keeps Antigravity selected with no warning, and sending starts a fresh session",
        first_clicked
            && first_reset
            && first_toast.is_null()
            && first_restarted
            && first_clean,
        json!({
            "resetDraft": unstarted_composer_text(&d_first_reset),
            "resetHarness": controls(&d_first_reset)["harness"],
            "toast": first_toast,
            "newSession": d_first_new["session"]["id"] != json!(rewind_sid),
            "freshMemory": first_clean,
        }),
    );

    j.step("Goal sheet lists Antigravity for New session and switches budget unit to Tokens");
    shell.fill("composer:input", "Keep tests green");
    shell.click("composer:goal");
    let (goal_ready, _) = shell.wait(SETTLE, |d| {
        goal_view(d)["ready"] == json!(true) && painted(d, "goal-runin:new")
    });
    shell.click("goal-runin:new");
    let (new_session_ready, d_goal_claude) = shell.wait(PAINT, |d| {
        painted(d, "goal-harness:antigravity")
            && goal_view(d)["runIn"]["mode"] == json!("new")
            && goal_view(d)["runIn"]["harness"] == json!("claude")
            && goal_view(d)["fields"]["unit"] == json!("usd")
    });
    shell.click("goal-harness:antigravity");
    let (goal_agy, d_goal_agy) = shell.wait(PAINT, |d| {
        goal_view(d)["runIn"]["harness"] == json!("antigravity")
            && goal_view(d)["fields"]["unit"] == json!("tokens")
            && painted(d, "goal-limit:budget")
    });
    j.guard(
        "Goal sheet shows Antigravity harness option and switches budget limit to Tokens",
        goal_ready && new_session_ready && goal_agy,
        json!({
            "beforeUnit": goal_view(&d_goal_claude)["fields"]["unit"],
            "afterHarness": goal_view(&d_goal_agy)["runIn"]["harness"],
            "afterUnit": goal_view(&d_goal_agy)["fields"]["unit"],
            "budgetFieldPainted": painted(&d_goal_agy, "goal-limit:budget"),
        }),
    );

    j.step("A Validate chat in bypass shows it, and picking another mode restarts it");
    shell.press_key("escape");
    let validate_id = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::Validate,
                "E2E_MODE_FLIP".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Antigravity),
                    permission_mode: Some(PermissionMode::BypassPermissions),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start Validate in bypass");
        client
            .launch_and_converse(session.id.clone())
            .await
            .expect("launch Validate in bypass");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    j.alias(&validate_id, "$VALIDATE_AGY");
    let (validate_open, _) = open_from_sessions(&mut shell, &validate_id);
    let (answered, d_validate) = shell.wait(SETTLE, |d| {
        d["session"]["rows"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r["kind"] == "assistant"
                    && r["text"]
                        .as_str()
                        .is_some_and(|t| t.ends_with("E2E_MODE_FLIP"))
            })
        })
    });
    let validate_shown = controls(&d_validate)["permission"].clone();
    let launches_in_bypass = agy_stub::launches(&sandbox).len();
    let pick = |shell: &mut Shell, mode: &str| {
        shell.click("status:permission");
        let item = format!("status:permission:{mode}");
        let picked = shell.wait(PAINT, |d| painted(d, &item)).0 && shell.click(&item);
        let (shown, _) = shell.wait(SETTLE, |d| {
            controls(d)["permission"]["mode"] == json!(mode)
                && d["session"]["link"] == json!("attached")
        });
        picked && shown
    };
    let to_default = pick(&mut shell, "default");
    let (relaunched, _) = shell.wait(SETTLE, |_| {
        agy_stub::launches(&sandbox).len() - launches_in_bypass == 1
    });
    let to_bypass = pick(&mut shell, "bypassPermissions");
    let (relaunched_again, _) = shell.wait(SETTLE, |_| {
        agy_stub::launches(&sandbox).len() - launches_in_bypass == 2
    });
    j.guard(
        "the status bar shows bypass in Validate after agy reports its own mode, and each pick across bypass restarts agy",
        validate_open
            && answered
            && validate_shown["mode"] == json!("bypassPermissions")
            && to_default
            && relaunched
            && to_bypass
            && relaunched_again,
        json!({
            "shown": validate_shown,
            "toDefault": to_default,
            "toBypass": to_bypass,
            "relaunches": agy_stub::launches(&sandbox).len() - launches_in_bypass,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

fn stage_agy_version(sandbox: &Sandbox, version: &str) -> std::path::PathBuf {
    let real = sandbox.root.join("bin").join(if cfg!(windows) {
        "agy-real.exe"
    } else {
        "agy-real"
    });
    if !real.exists() {
        let exe = std::path::Path::new(env!("CARGO_BIN_EXE_agy_stub"));
        std::fs::hard_link(exe, &real)
            .or_else(|_| hyprlayer_core::process::copy_executable(exe, &real))
            .expect("stage agy-real");
    }
    let real_sh = real.to_string_lossy().replace('\\', "/");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"{version}\"; exit 0; fi\nexec \"{real_sh}\" \"$@\"\n"
    );
    sandbox.stage_tool("antigravity", &script)
}

fn lead_dock(d: &Value) -> &Value {
    &d["shell"]["lead"]
}

fn lead_view(d: &Value) -> &Value {
    &lead_dock(d)["view"]
}

fn psettings(d: &Value) -> &Value {
    &d["shell"]["projectSettings"]
}

fn in_viewport(bounds: gpui::Bounds<gpui::Pixels>, w: f32, h: f32) -> bool {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let right = f32::from(bounds.right());
    let top = f32::from(bounds.top());
    let bottom = f32::from(bounds.bottom());
    bw > 0.0 && bh > 0.0 && left >= -1.0 && right <= w + 1.0 && top >= -1.0 && bottom <= h + 1.0
}

fn tips(dump: &Value) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str()?.strip_prefix("tooltip:").map(str::to_string))
        .collect()
}

fn hover_tips(shell: &mut Shell, id: &str) -> Vec<String> {
    shell.move_to(gpui::point(gpui::px(600.0), gpui::px(300.0)));
    shell
        .cx
        .executor()
        .advance_clock(Duration::from_millis(400));
    shell.cx.run_until_parked();
    let Some(at) = shell.bounds_of(id).map(|b| b.center()) else {
        return Vec::new();
    };
    shell.move_to(at);
    shell
        .cx
        .executor()
        .advance_clock(Duration::from_millis(700));
    shell.cx.run_until_parked();
    tips(&shell.dump())
}

#[test]
fn gpui_antigravity_lead() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if let Ok(out) = std::env::var("HYPRLAYER_CAPTURE_AGY_LEAD") {
        capture::run(&io, std::path::Path::new(&out));
        return;
    }
    let sandbox = Sandbox::new();
    hyprlayer_e2e::goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    stage_agy_version(&sandbox, "1.6.7");
    let mut j = Journey::new("gpui_antigravity_lead", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle().block_on(async {
        client
            .announce_client(
                "e2e".into(),
                "e2e".into(),
                hyprlayer_server::events::TARGETED_EVENTS
                    .map(str::to_string)
                    .to_vec(),
            )
            .await
            .expect("announce_client");
    });
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.tab_titles.enabled = false;
        client
            .set_app_settings(settings)
            .await
            .expect("disable tab titles");
    });

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 900.0);
    let (connected, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, &format!("projects:{project}"))
    });

    j.step("Project settings Lead Engineer selects Antigravity, disables Remote Control, and preserves choice on older server");
    let path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
    let (nav_ready, _) = shell.wait(SETTLE, |d| painted(d, "psettings-nav:lead"));
    shell.click("psettings-nav:lead");
    let (lead_tab, _) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-lead")
            && painted(d, "psettings-lead:harness:default")
            && painted(d, "psettings-lead:harness:claude")
            && painted(d, "psettings-lead:harness:codex")
            && painted(d, "psettings-lead:harness:antigravity")
    });
    shell.click("psettings-lead:harness:antigravity");
    let (saved_agy, _) = shell.wait(SETTLE, |d| {
        psettings(d)["lead"]["harness"] == json!("antigravity")
            && psettings(d)["lead"]["saving"] == json!(false)
    });
    let server_project_harness = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings")
        .agent_control
        .lead()
        .project_harnesses
        .get(&project)
        .copied();
    shell.click("psettings-lead:remote");
    shell.next_frames(3);
    let d_remote_try = shell.dump();
    let remote_stayed_off = psettings(&d_remote_try)["lead"]["remoteControl"] == json!(false)
        && io
            .handle()
            .block_on(client.list_leads())
            .expect("list_leads")
            .into_iter()
            .find(|l| l.project_path == project)
            .is_some_and(|l| !l.remote_control);

    let old_proxy_dir = sandbox.root.join("p2");
    let old_proxy =
        hyprlayer_e2e::proxy::Proxy::start(io.handle(), &old_proxy_dir, sandbox.socket());
    old_proxy.hide_features(&["antigravity_lead"]);
    let mut old_shell = Shell::open_as(&io, &sandbox, "old", |c| {
        hyprlayer_desktop::config::Config {
            target: hyprlayer_client::hosts::Target::LocalProfile(old_proxy_dir.clone()),
            ..c
        }
    });
    old_shell.resize(1280.0, 900.0);
    old_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, &format!("projects:{project}"))
    });
    let old_path = project.clone();
    old_shell.nav(move |n, window, cx| n.project_settings(&old_path, window, cx));
    old_shell.wait(SETTLE, |d| painted(d, "psettings-nav:lead"));
    old_shell.click("psettings-nav:lead");
    let (old_lead_tab, d_old_ps) = old_shell.wait(SETTLE, |d| {
        painted(d, "psettings-lead")
            && painted(d, "psettings-lead:rules-file")
            && psettings(d)["lead"]["harness"] == json!("antigravity")
    });
    let old_agy_hidden = !painted(&d_old_ps, "psettings-lead:harness:antigravity");
    let rules_before = psettings(&d_old_ps)["lead"]["followsRulesFile"]
        .as_bool()
        .unwrap_or(false);
    old_shell.click("psettings-lead:rules-file");
    let (rules_flipped, _) = old_shell.wait(SETTLE, |d| {
        psettings(d)["lead"]["followsRulesFile"] == json!(!rules_before)
            && io
                .handle()
                .block_on(client.get_app_settings())
                .ok()
                .and_then(|s| s.agent_control.lead().projects.get(&project).copied())
                .is_some()
    });
    let harness_preserved = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings")
        .agent_control
        .lead()
        .project_harnesses
        .get(&project)
        .copied();
    old_shell.quit();
    drop(old_proxy);
    shell.click("psettings-close");
    shell.wait(PAINT, |d| psettings(d).is_null());

    j.guard(
        "Project settings selects Antigravity, keeps Remote Control disabled, and an older server preserves Antigravity across rules toggle",
        connected
            && nav_ready
            && lead_tab
            && saved_agy
            && server_project_harness == Some(Harness::Antigravity)
            && remote_stayed_off
            && old_lead_tab
            && old_agy_hidden
            && rules_flipped
            && harness_preserved == Some(Harness::Antigravity),
        json!({
            "projectHarness": server_project_harness.map(|h| h.as_str()),
            "remoteStayedOff": remote_stayed_off,
            "oldAgyHidden": old_agy_hidden,
            "oldDumpHarness": psettings(&d_old_ps)["lead"]["harness"],
            "rulesFlipped": rules_flipped,
            "preservedHarness": harness_preserved.map(|h| h.as_str()),
        }),
    );

    j.step("Antigravity Lead starts from board dock, shows model/effort/ctx, and hides Remote Control even when previously on");
    io.handle().block_on(async {
        client
            .set_lead_harness(project.clone(), Some(Harness::Claude))
            .await
            .expect("switch to claude");
        client
            .set_lead_remote_control(project.clone(), true)
            .await
            .expect("enable remote control on claude");
        client
            .set_lead_harness(project.clone(), Some(Harness::Antigravity))
            .await
            .expect("switch back to antigravity");
    });
    let ps_path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&ps_path, window, cx));
    shell.wait(SETTLE, |d| painted(d, "psettings-nav:lead"));
    shell.click("psettings-nav:lead");
    let (ps_off_for_agy, d_ps_rc) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-lead:remote") && psettings(d)["lead"]["remoteControl"] == json!(false)
    });
    shell.click("psettings-lead:remote");
    shell.next_frames(3);
    let rc_still_saved_for_claude = io
        .handle()
        .block_on(client.list_leads())
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == project)
        .is_some_and(|l| l.remote_control);
    shell.click("psettings-close");
    shell.wait(PAINT, |d| psettings(d).is_null());

    shell.click(&format!("projects:{project}"));
    let (dock_ready, d_dock) = shell.wait(SETTLE, |d| {
        painted(d, "lead-dock")
            && painted(d, "lead-dock-input")
            && painted(d, "lead-dock-remote")
            && lead_dock(d)["harness"] == json!("antigravity")
    });
    let dock_remote_tip = hover_tips(&mut shell, "lead-dock-remote");
    shell.click("lead-dock-remote");
    shell.next_frames(3);
    let d_dock_after_click = shell.dump();
    let dock_remote_disabled = painted(&d_dock, "lead-dock-remote")
        && !painted(&d_dock, "lead-dock-open")
        && !painted(&d_dock, "lead-dock-copy")
        && dock_remote_tip
            .iter()
            .any(|t| t == "Antigravity can't share a chat that runs inside Hyprlayer yet.")
        && lead_dock(&d_dock_after_click)["remoteControl"] == json!(false)
        && lead_dock(&d_dock_after_click)["remoteUrl"].is_null()
        && d_dock_after_click["shell"]["toast"].is_null();
    shell.click("lead-dock-input");
    shell.type_text("E2E_STREAM");
    shell.click("lead-ask-send");
    let (agy_lead_open, d_open) = shell.wait(Duration::from_secs(120), |d| {
        lead_dock(d)["dock"] == json!("open")
            && controls(d)["harness"] == json!("antigravity")
            && lead_view(d)["link"] == json!("attached")
            && lead_view(d)["streaming"] == json!(false)
            && lead_dock(d)["chat"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("Streamed reply."))
                })
            })
            && painted(d, "status:model")
            && painted(d, "status:effort")
            && painted(d, "status:ctx")
    });
    let panel_remote_tip = hover_tips(&mut shell, "lead-dock-panel-remote");
    shell.click("lead-dock-panel-remote");
    shell.next_frames(3);
    let d_panel_after_click = shell.dump();
    let panel_remote_disabled = painted(&d_open, "lead-dock-panel-remote")
        && !painted(&d_open, "lead-dock-open")
        && !painted(&d_open, "lead-dock-panel-open")
        && !painted(&d_open, "lead-dock-panel-copy")
        && panel_remote_tip
            .iter()
            .any(|t| t == "Antigravity can't share a chat that runs inside Hyprlayer yet.")
        && lead_dock(&d_panel_after_click)["remoteControl"] == json!(false)
        && lead_dock(&d_panel_after_click)["remoteUrl"].is_null()
        && lead_dock(&d_panel_after_click)["error"].is_null()
        && d_panel_after_click["shell"]["toast"].is_null();
    let rc_still_saved_after_header_clicks = io
        .handle()
        .block_on(client.list_leads())
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == project)
        .is_some_and(|l| l.remote_control);
    j.guard(
        "Antigravity Lead shows disabled Remote Control button with reason tooltip, no link or error, and keeps saved Remote Control untouched",
        ps_off_for_agy
            && psettings(&d_ps_rc)["lead"]["remoteControl"] == json!(false)
            && rc_still_saved_for_claude
            && rc_still_saved_after_header_clicks
            && dock_ready
            && dock_remote_disabled
            && agy_lead_open
            && panel_remote_disabled,
        json!({
            "projectSettingsRemoteOff": ps_off_for_agy,
            "remoteSavedForClaude": rc_still_saved_for_claude && rc_still_saved_after_header_clicks,
            "dockRemoteDisabled": dock_remote_disabled,
            "panelRemoteDisabled": panel_remote_disabled,
            "harness": controls(&d_open)["harness"],
            "model": controls(&d_open)["model"]["active"],
            "effort": controls(&d_open)["effort"]["label"],
            "context": controls(&d_open)["context"],
        }),
    );

    j.step("AgyPosture::for_lead keeps Auto/Plan/Default in-process and relaunches with accurate bar modes for AcceptEdits/DontAsk/Bypass");
    let (starts_auto, _) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == json!("auto")
    });
    let launches_before = agy_stub::launches(&sandbox).len();
    let pick_mode = |shell: &mut Shell, mode: &str| {
        shell.click("status:permission");
        let item = format!("status:permission:{mode}");
        let clicked = shell.wait(PAINT, |d| painted(d, &item)).0 && shell.click(&item);
        let (shown, d) = shell.wait(SETTLE, |d| {
            controls(d)["permission"]["mode"] == json!(mode)
                && lead_view(d)["link"] == json!("attached")
        });
        (clicked && shown, controls(&d)["permission"]["mode"].clone())
    };
    let (to_plan, m_plan) = pick_mode(&mut shell, "plan");
    let (to_default, m_default) = pick_mode(&mut shell, "default");
    let (to_auto, m_auto) = pick_mode(&mut shell, "auto");
    let launches_in_process = agy_stub::launches(&sandbox).len() - launches_before;

    let (to_accept, m_accept) = pick_mode(&mut shell, "acceptEdits");
    let (r1, _) = shell.wait(SETTLE, |_| {
        agy_stub::launches(&sandbox).len() - launches_before == 1
    });
    let (to_dont_ask, m_dont_ask) = pick_mode(&mut shell, "dontAsk");
    let (r2, _) = shell.wait(SETTLE, |_| {
        agy_stub::launches(&sandbox).len() - launches_before == 2
    });
    let (to_bypass, m_bypass) = pick_mode(&mut shell, "bypassPermissions");
    let (r3, _) = shell.wait(SETTLE, |_| {
        agy_stub::launches(&sandbox).len() - launches_before == 3
    });
    let total_relaunches = agy_stub::launches(&sandbox).len() - launches_before;
    j.guard(
        "Auto/Plan/Default cause zero relaunches while AcceptEdits, DontAsk, and Bypass each relaunch once and display their picked mode",
        starts_auto
            && to_plan
            && to_default
            && to_auto
            && launches_in_process == 0
            && to_accept
            && r1
            && to_dont_ask
            && r2
            && to_bypass
            && r3
            && total_relaunches == 3,
        json!({
            "inProcessRelaunches": launches_in_process,
            "inProcessModes": [m_plan, m_default, m_auto],
            "relaunchModes": [m_accept, m_dont_ask, m_bypass],
            "totalRelaunches": total_relaunches,
        }),
    );

    j.step("switching a running project Lead Antigravity <-> Claude shows pending banner and opens successor in the same panel");
    let first_agy_sid = lead_dock(&shell.dump())["session"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| lead_dock(d)["dock"] == json!("closed"));
    io.handle()
        .block_on(client.set_lead_harness(project.clone(), Some(Harness::Claude)))
        .expect("switch running lead to claude");
    let (claude_pending, _) = shell.wait(SETTLE, |d| {
        painted(d, "lead-dock-harness-pending") && lead_dock(d)["harness"] == json!("claude")
    });
    shell.click("lead-dock-input");
    shell.type_text("E2E_SWITCH_TO_CLAUDE");
    shell.click("lead-ask-send");
    let (claude_open, d_claude) = shell.wait(Duration::from_secs(120), |d| {
        lead_dock(d)["dock"] == json!("open")
            && controls(d)["harness"] == json!("claude")
            && lead_dock(d)["session"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s != first_agy_sid)
            && lead_view(d)["link"] == json!("attached")
            && lead_view(d)["streaming"] == json!(false)
            && lead_dock(d)["remoteControl"] == json!(true)
            && lead_dock(d)["remoteUrl"]
                .as_str()
                .is_some_and(|u| u.starts_with("https://claude.ai/code/"))
            && painted(d, "lead-dock-panel-remote")
            && painted(d, "lead-dock-panel-open")
    });
    let claude_sid = lead_dock(&d_claude)["session"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| lead_dock(d)["dock"] == json!("closed"));
    io.handle()
        .block_on(client.set_lead_harness(project.clone(), Some(Harness::Antigravity)))
        .expect("switch running lead back to antigravity");
    let (agy_pending, agy_pending_keeps_live_remote) =
        verify_pending_antigravity_live_remote(&io, &client, &mut shell, &project);
    shell.click("lead-dock-input");
    shell.type_text("E2E_SWITCH_BACK_AGY");
    shell.click("lead-ask-send");
    let (agy_back_open, d_agy_back) = shell.wait(Duration::from_secs(120), |d| {
        lead_dock(d)["dock"] == json!("open")
            && controls(d)["harness"] == json!("antigravity")
            && lead_dock(d)["session"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s != claude_sid)
            && lead_view(d)["link"] == json!("attached")
            && lead_view(d)["streaming"] == json!(false)
    });
    let agy_back_clean = painted(&d_agy_back, "lead-dock-panel-remote")
        && !painted(&d_agy_back, "lead-dock-panel-open")
        && !painted(&d_agy_back, "lead-dock-panel-copy")
        && lead_dock(&d_agy_back)["remoteControl"] == json!(false)
        && lead_dock(&d_agy_back)["remoteUrl"].is_null()
        && lead_dock(&d_agy_back)["error"].is_null()
        && d_agy_back["shell"]["toast"].is_null();
    j.guard(
        "both Antigravity -> Claude and Claude -> Antigravity hand off cleanly while keeping live Remote Control controllable until handoff",
        claude_pending
            && claude_open
            && agy_pending
            && agy_pending_keeps_live_remote
            && agy_back_open
            && agy_back_clean,
        json!({
            "claudePending": claude_pending,
            "claudeHarness": controls(&d_claude)["harness"],
            "claudeRemoteRestored": lead_dock(&d_claude)["remoteControl"],
            "claudeHasRemoteUrl": lead_dock(&d_claude)["remoteUrl"].is_string(),
            "agyPending": agy_pending,
            "agyPendingKeepsLiveRemote": agy_pending_keeps_live_remote,
            "agyBackHarness": controls(&d_agy_back)["harness"],
            "agyBackClean": agy_back_clean,
        }),
    );

    j.step("narrow 1000x620 window keeps Antigravity Lead controls painted inside the viewport");
    shell.resize(1000.0, 620.0);
    let (narrow_ready, _) = shell.wait(PAINT, |d| {
        painted(d, "status:model")
            && painted(d, "status:permission")
            && painted(d, "composer:input")
            && painted(d, "lead-dock-panel-header")
    });
    let ids = [
        "status:model",
        "status:permission",
        "composer:input",
        "lead-dock-panel-header",
    ];
    let checks: Vec<(&str, bool)> = ids
        .into_iter()
        .map(|id| {
            let ok = shell
                .bounds_of(id)
                .is_some_and(|b| in_viewport(b, 1000.0, 620.0));
            (id, ok)
        })
        .collect();
    j.guard(
        "all key Lead controls have non-empty bounds inside 1000x620",
        narrow_ready && checks.iter().all(|(_, ok)| *ok),
        json!({
            "boundsOk": checks.iter().map(|(id, ok)| json!({ "id": id, "ok": ok })).collect::<Vec<_>>(),
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

fn verify_pending_antigravity_live_remote(
    io: &Io,
    client: &hyprlayer_server::client::RpcClient,
    shell: &mut Shell,
    project: &str,
) -> (bool, bool) {
    let (agy_pending, d_pending) = shell.wait(SETTLE, |d| {
        painted(d, "lead-dock-harness-pending") && lead_dock(d)["harness"] == json!("antigravity")
    });
    let dock_keeps_live = painted(&d_pending, "lead-dock-remote")
        && painted(&d_pending, "lead-dock-open")
        && painted(&d_pending, "lead-dock-copy")
        && lead_dock(&d_pending)["remoteControl"] == json!(true)
        && lead_dock(&d_pending)["remoteUrl"]
            .as_str()
            .is_some_and(|u| u.starts_with("https://claude.ai/code/"));

    let ps_path = project.to_string();
    shell.nav(move |n, window, cx| n.project_settings(&ps_path, window, cx));
    shell.wait(SETTLE, |d| painted(d, "psettings-nav:lead"));
    shell.click("psettings-nav:lead");
    let (ps_shows_on, _) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-lead:remote") && psettings(d)["lead"]["remoteControl"] == json!(true)
    });
    shell.click("psettings-lead:remote");
    let (ps_turned_off, _) = shell.wait(SETTLE, |d| {
        psettings(d)["lead"]["remoteControl"] == json!(false)
    });
    shell.click("psettings-close");
    shell.wait(PAINT, |d| psettings(d).is_null());

    io.handle().block_on(async {
        client
            .set_lead_harness(project.to_string(), Some(Harness::Claude))
            .await
            .expect("switch to claude to re-enable remote control");
        client
            .set_lead_remote_control(project.to_string(), true)
            .await
            .expect("re-enable remote control");
        client
            .set_lead_harness(project.to_string(), Some(Harness::Antigravity))
            .await
            .expect("switch back to antigravity pending");
    });
    let (dock_live_again, _) = shell.wait(SETTLE, |d| {
        painted(d, "lead-dock-harness-pending")
            && painted(d, "lead-dock-open")
            && painted(d, "lead-dock-remote")
            && lead_dock(d)["remoteControl"] == json!(true)
    });
    shell.click("lead-dock-remote");
    let (dock_turned_off, d_off) = shell.wait(SETTLE, |d| {
        lead_dock(d)["remoteControl"] == json!(false)
            && lead_dock(d)["remoteUrl"].is_null()
            && !painted(d, "lead-dock-open")
            && !painted(d, "lead-dock-copy")
            && painted(d, "lead-dock-remote")
    });
    let off_tip = hover_tips(shell, "lead-dock-remote");
    let off_is_unavailable = off_tip
        .iter()
        .any(|t| t == "Antigravity can't share a chat that runs inside Hyprlayer yet.")
        && d_off["shell"]["toast"].is_null();

    io.handle().block_on(async {
        client
            .set_lead_harness(project.to_string(), Some(Harness::Claude))
            .await
            .expect("switch to claude for handoff check");
        client
            .set_lead_remote_control(project.to_string(), true)
            .await
            .expect("enable remote control before handoff");
        client
            .set_lead_harness(project.to_string(), Some(Harness::Antigravity))
            .await
            .expect("switch to antigravity before handoff");
    });
    shell.wait(SETTLE, |d| {
        painted(d, "lead-dock-harness-pending") && lead_dock(d)["harness"] == json!("antigravity")
    });

    (
        agy_pending,
        dock_keeps_live
            && ps_shows_on
            && ps_turned_off
            && dock_live_again
            && dock_turned_off
            && off_is_unavailable,
    )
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
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::desktop::{painted, settle};
    use hyprlayer_e2e::flows::onboard_and_import;
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

    use super::{SETTLE, controls, lead_dock, lead_view, psettings, stage_agy_version};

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

    struct HeadlessShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl HeadlessShell {
        fn open(io: &Io, sandbox: &Sandbox, width: f32, height: f32) -> Self {
            let proxy_dir = sandbox.root.join("cap-proxy");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join("cap-desktop");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = settle(
                Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile"),
            );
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
                .open_window(size(px(width), px(height)), |window, cx| {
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

        fn open_project_settings(&mut self, path: &str) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            let path = path.to_string();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| n.project_settings(&path, window, cx));
            });
            self.cx.run_until_parked();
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
        hyprlayer_e2e::goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
        stage_agy_version(&sandbox, "1.6.7");
        let mut j = Journey::new("gpui_antigravity_lead_capture", &sandbox);
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        io.handle().block_on(async {
            client
                .announce_client(
                    "e2e".into(),
                    "e2e".into(),
                    hyprlayer_server::events::TARGETED_EVENTS
                        .map(str::to_string)
                        .to_vec(),
                )
                .await
                .expect("announce_client");
        });
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
        io.handle().block_on(async {
            let mut settings = client.get_app_settings().await.expect("get_app_settings");
            settings.tab_titles.enabled = false;
            client
                .set_app_settings(settings)
                .await
                .expect("disable tab titles");
            client
                .set_lead_harness(project.clone(), Some(Harness::Claude))
                .await
                .expect("set claude");
            client
                .set_lead_remote_control(project.clone(), true)
                .await
                .expect("enable remote control");
            client
                .set_lead_harness(project.clone(), Some(Harness::Antigravity))
                .await
                .expect("switch to antigravity");
        });

        let mut shell = HeadlessShell::open(io, &sandbox, 1280.0, 860.0);
        shell.wait(SETTLE, |d| {
            d["connection"]["state"] == json!("connected")
                && painted(d, &format!("projects:{project}"))
        });
        shell.click(&format!("projects:{project}"));
        shell.wait(SETTLE, |d| painted(d, "lead-dock"));

        shell.open_project_settings(&project);
        shell.wait(SETTLE, |d| painted(d, "psettings-nav:lead"));
        shell.click("psettings-nav:lead");
        shell.wait(SETTLE, |d| {
            painted(d, "psettings-lead:remote")
                && psettings(d)["lead"]["harness"] == json!("antigravity")
                && psettings(d)["lead"]["remoteControl"] == json!(false)
        });
        shell.save(out, "01-project-settings-rc-disabled-agy");

        shell.click("psettings-close");
        shell.wait(SETTLE, |d| psettings(d).is_null());
        shell.click("lead-dock-input");
        shell.type_text("E2E_STREAM");
        shell.click("lead-ask-send");
        let d_agy = shell.wait(Duration::from_secs(120), |d| {
            lead_dock(d)["dock"] == json!("open")
                && controls(d)["harness"] == json!("antigravity")
                && lead_view(d)["link"] == json!("attached")
                && lead_view(d)["streaming"] == json!(false)
        });
        let agy_sid = lead_dock(&d_agy)["session"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        shell.save(out, "02-lead-panel-agy-after-claude-rc");

        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| lead_dock(d)["dock"] == json!("closed"));
        io.handle()
            .block_on(client.set_lead_harness(project.clone(), Some(Harness::Claude)))
            .expect("switch back to claude");
        shell.wait(SETTLE, |d| painted(d, "lead-dock-harness-pending"));
        shell.click("lead-dock-input");
        shell.type_text("E2E_SWITCH_TO_CLAUDE");
        shell.click("lead-ask-send");
        shell.wait(Duration::from_secs(120), |d| {
            lead_dock(d)["dock"] == json!("open")
                && controls(d)["harness"] == json!("claude")
                && lead_dock(d)["session"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s != agy_sid)
                && lead_view(d)["link"] == json!("attached")
                && lead_view(d)["streaming"] == json!(false)
                && lead_dock(d)["remoteControl"] == json!(true)
                && lead_dock(d)["remoteUrl"].is_string()
                && painted(d, "lead-dock-panel-open")
        });
        shell.save(out, "03-lead-panel-claude-after-agy-claude");
        drop(server);
    }
}
