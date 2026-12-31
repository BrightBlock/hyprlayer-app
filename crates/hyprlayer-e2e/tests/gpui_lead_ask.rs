//! The Lead's dock through the GPUI shell: the ask bar sends (the draft stays while the call is in
//! flight and clears when it lands) and the send opens the dock; minimized, it stays down as the Lead
//! replies, then expands onto the Lead's transcript beside its panel (Running, Host, the splitter), Remote Control's link copies through the clipboard seam,
//! and the dock minimizes. Needs `--features gpui`.

use std::time::Duration;

use gpui::{AppContext as _, Context, Focusable as _};
use gpui::{
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    point, px,
};
use hyprlayer_core::models::goal::{Goal, GoalCheck, GoalLimits, GoalSource, GoalSpec};
use hyprlayer_core::models::{AgentControlLevel, LogCursor, PtyAgentState};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::library::DOC;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::{Navigation, Route};
use hyprlayer_desktop::notify::{self, Target};
use hyprlayer_desktop::tabs::tree::{SESSION, TabSpec};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, launch_log, set_engine, set_level, stage_pty_hook_claude,
    tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::desktop::{Shell, notified, notified_since, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::shell::file_exists;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);
/// `goal_claude`'s Remote Control link.
const REMOTE_URL: &str = "https://claude.ai/code/session_e2e_lead";

fn lead(dump: &Value) -> &Value {
    &dump["shell"]["lead"]
}

fn phase(dump: &Value) -> &Value {
    &lead(dump)["dock"]
}

/// The mounted chat's rows as `kind: text`.
fn chat(dump: &Value) -> Vec<String> {
    lead(dump)["chat"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| format!("{}: {}", text(r, "/kind"), text(r, "/text")))
                .collect()
        })
        .unwrap_or_default()
}

fn event(shell: &mut Shell, input: PlatformInput) {
    shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.dispatch_event(input, cx);
        })
        .expect("the window is open");
    shell.cx.run_until_parked();
}

/// Drags the centre of `id` sideways by `dx`, with a nudge first so GPUI starts the drag.
fn drag_x(shell: &mut Shell, id: &str, dx: f32) -> bool {
    let Some(from) = shell.bounds_of(id).map(|b| b.center()) else {
        return false;
    };
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let nudge = point(from.x + px(dx.signum() * 4.0), from.y);
    let to = point(from.x + px(dx), from.y);
    event(
        shell,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
    );
    for position in [nudge, to] {
        event(
            shell,
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(button),
                modifiers,
            }),
        );
    }
    event(
        shell,
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: to,
            modifiers,
            click_count: 1,
        }),
    );
    true
}

/// The shown workstream's tab keys, every pane's.
fn tab_keys(dump: &Value) -> Vec<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .filter_map(|t| t["key"].as_str().map(str::to_string))
        .collect()
}

fn tab_title(dump: &Value, key: &str) -> Option<String> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
    .find(|t| t["key"] == key)
    .and_then(|t| t["title"].as_str().map(str::to_string))
}

fn active_key(dump: &Value) -> Option<&str> {
    let pane = &dump["shell"]["tabs"]["panes"][0];
    (pane["tabs"].as_array().into_iter().flatten())
        .find(|t| t["id"] == pane["active"])
        .and_then(|t| t["key"].as_str())
}

fn parsed(result: &Value) -> Value {
    match tool_failed(result) {
        true => json!({ "error": tool_text(result) }),
        false => serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null),
    }
}

#[test]
fn gpui_lead_ask() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_lead_ask", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let repo_b = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let project_b = io
        .handle()
        .block_on(j.call(
            &client,
            Request::ImportProject {
                path: sandbox.as_given(&repo_b).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        ))
        .expect("import second project");
    let project_b = text(&project_b, "/path");
    // The Lead spawns a child below, as `lead_stage_spawn` does.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let mut shell = Shell::open(&io, &sandbox);

    j.step("each project keeps its own Lead ask draft across switching projects, Settings, and a refusal");
    let row = format!("projects:{project}");
    let row_b = format!("projects:{project_b}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row) && painted(d, &row_b));
    let open_board = |shell: &mut Shell, tile: &str, path: &str| {
        shell.click(tile)
            && shell
                .wait(SETTLE, |d| {
                    d["shell"]["route"]["project"] == json!(path) && painted(d, "lead-dock")
                })
                .0
    };
    let focus_ask = |shell: &mut Shell| {
        shell.nav(|n, window, cx| {
            if let Some(a) = n.lead_ask(cx) {
                a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
            }
        });
    };
    let on_a = open_board(&mut shell, &row, &project);
    focus_ask(&mut shell);
    shell.type_text("E2E_DRAFT_A");
    shell.nav(|n, _, cx| n.go(Route::Settings, cx));
    let (in_settings, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == "settings");
    let back_from_settings = open_board(&mut shell, &row, &project);
    let after_settings = lead(&shell.dump())["ask"].clone();
    let on_b = open_board(&mut shell, &row_b, &project_b);
    let b_initial = lead(&shell.dump())["ask"].clone();
    focus_ask(&mut shell);
    shell.type_text("E2E_DRAFT_B");
    let back_to_a = open_board(&mut shell, &row, &project);
    let a_after_b = lead(&shell.dump())["ask"].clone();
    let back_to_b = open_board(&mut shell, &row_b, &project_b);
    let b_after_a = lead(&shell.dump())["ask"].clone();
    sandbox.git(&repo_b, &["checkout", "--detach", "HEAD"]);
    focus_ask(&mut shell);
    shell.key("enter");
    let (refused, d_refused) = shell.wait(SETTLE, |d| {
        lead(d)["sending"] == json!(false) && !lead(d)["error"].is_null()
    });
    let b_after_refusal = lead(&d_refused)["ask"].clone();
    let check_a = open_board(&mut shell, &row, &project);
    let d_a = shell.dump();
    let a_clean = lead(&d_a)["ask"] == json!("E2E_DRAFT_A") && lead(&d_a)["error"].is_null();
    let check_b = open_board(&mut shell, &row_b, &project_b);
    let d_b = shell.dump();
    let b_kept_refusal =
        lead(&d_b)["ask"] == json!("E2E_DRAFT_B") && !lead(&d_b)["error"].is_null();
    j.guard(
        "each project keeps its ask draft before start and after a refusal, isolated from other projects",
        listed
            && on_a
            && in_settings
            && back_from_settings
            && after_settings == json!("E2E_DRAFT_A")
            && on_b
            && b_initial == json!("")
            && back_to_a
            && a_after_b == json!("E2E_DRAFT_A")
            && back_to_b
            && b_after_a == json!("E2E_DRAFT_B")
            && refused
            && b_after_refusal == json!("E2E_DRAFT_B")
            && check_a
            && a_clean
            && check_b
            && b_kept_refusal,
        json!({
            "afterSettings": after_settings,
            "bInitial": b_initial,
            "aAfterB": a_after_b,
            "bAfterA": b_after_a,
            "bAfterRefusal": b_after_refusal,
            "aClean": a_clean,
            "bKeptRefusal": b_kept_refusal,
        }),
    );
    j.step("a Lead refusal shows as a toast when its ask bar is no longer on screen");
    let refusal = lead(&d_b)["error"].clone();
    let toast = |d: &Value| d["shell"]["toast"].clone();
    let on_screen_toast = toast(&d_refused);
    let refused_after =
        |shell: &mut Shell, leave: &dyn Fn(&mut Navigation, &mut Context<Navigation>)| {
            let back = open_board(shell, &row_b, &project_b);
            focus_ask(shell);
            let nav = shell
                .cx
                .read(|cx| shell.desktop.read(cx).navigation.clone());
            let left = shell
                .cx
                .update_window(shell.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(Keystroke::parse("enter").expect("a keystroke"), cx);
                    nav.update(cx, |n, cx| leave(n, cx));
                });
            let (toasted, d) = shell.wait(PAINT, |d| toast(d)["tone"] == "bad");
            let same = toast(&d)["message"] == refusal["message"]
                && toast(&d)["body"] == refusal["remedy"]
                && refusal["remedy"].is_string();
            shell.click("toast:dismiss");
            let (dismissed, _) = shell.wait(PAINT, |d| toast(d).is_null());
            back && left.is_ok() && toasted && same && dismissed
        };
    let from_other_board = refused_after(&mut shell, &|n, cx| n.go(Route::project(&project), cx));
    let from_settings = refused_after(&mut shell, &|n, cx| n.go(Route::Settings, cx));
    let pause_deadline = std::time::Instant::now() + PAINT;
    while !shell.nav(|n, _, cx| {
        let settled = n.leads.read(cx).settled();
        if settled {
            n.leads.update(cx, |q, cx| q.set_active(false, cx));
        }
        settled
    }) && std::time::Instant::now() < pause_deadline
    {
        shell.wait(Duration::from_millis(50), |_| false);
    }
    let lead_off = refused_after(&mut shell, &|n, cx| {
        n.leads.update(cx, |q, cx| {
            let others = q.last().into_iter().flatten();
            let others = others.filter(|l| l.project_path != project_b).cloned();
            q.set(others.collect(), cx);
        })
    });
    shell.nav(|n, _, cx| {
        n.leads.update(cx, |q, cx| {
            q.set_active(true, cx);
            q.invalidate(cx);
        })
    });
    let back_on_b = open_board(&mut shell, &row_b, &project_b);
    let d_back = shell.dump();
    let kept_in_box = lead(&d_back)["ask"] == json!("E2E_DRAFT_B")
        && lead(&d_back)["error"]["code"] == refusal["code"];
    j.guard(
        "a refusal toasts its reason and remedy on another project's board, in Settings and once the project's Lead is off, and its ask bar keeps both",
        on_screen_toast.is_null()
            && from_other_board
            && from_settings
            && lead_off
            && back_on_b
            && kept_in_box,
        json!({
            "code": refusal["code"],
            "onScreenToast": on_screen_toast,
            "fromOtherBoard": from_other_board,
            "fromSettings": from_settings,
            "leadOff": lead_off,
            "keptInBox": kept_in_box,
        }),
    );
    open_board(&mut shell, &row, &project);
    focus_ask(&mut shell);
    shell.clear_field();

    j.step("the board's ask bar sends to the Lead and clears when the send lands");
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    j.guard(
        "the board shows the Lead's dock",
        listed && docked,
        json!({}),
    );
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_LEAD");
    shell.key("enter");
    let d = shell.dump();
    let in_flight = lead(&d)["sending"] == json!(true) && lead(&d)["ask"] == json!("E2E_LEAD");
    j.guard(
        "while the send is in flight the draft stays and the bar reports it",
        in_flight,
        json!({ "ask": lead(&d)["ask"], "sending": lead(&d)["sending"] }),
    );
    let (sent, d) = shell.wait(LEAD_START, |d| {
        lead(d)["sending"] == json!(false) && lead(d)["ask"] == json!("")
    });
    j.guard(
        "the field clears once the send lands, with no error",
        sent && d["shell"]["toast"].is_null(),
        json!({ "ask": lead(&d)["ask"], "toast": d["shell"]["toast"] }),
    );
    let (started, d) = shell.wait(SETTLE, |d| lead(d)["session"].is_string());
    j.guard(
        "the Lead's session starts",
        started,
        json!({ "session": lead(&d)["session"].is_string() }),
    );
    let session = text(lead(&d), "/session");

    // The user row may name the sending device, so it is matched by its start.
    let asked = |rows: &[String]| rows.iter().any(|r| r.starts_with("user: E2E_LEAD"));
    let answered = |rows: &[String]| rows.iter().any(|r| r == "assistant: counter is 1");

    j.step("the send expands the dock onto the Lead's chat, and a minimized dock stays down as the Lead replies");
    let (grown, d) = shell.wait(SETTLE, |d| {
        phase(d) == "open" && painted(d, "lead-dock-panel") && asked(&chat(d))
    });
    j.guard(
        "the send opens the dock on the Lead's chat with the sent message in it",
        grown,
        json!({ "phase": phase(&d), "asked": asked(&chat(&d)) }),
    );
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| phase(d) == "closed");
    let docked_anchors = ["lead-dock-header", "lead-dock-expand", "lead-dock-remote"];
    let (replied, d) = shell.wait(SETTLE, |d| text(lead(d), "/reply").contains("counter is 1"));
    if !replied {
        // Off the golden: whether the live list ever held the Lead, for a failure's cause.
        eprintln!(
            "reply timed out: session {} listed {} fetches {}",
            lead(&d)["session"],
            d["lists"]["sessions"],
            d["fetches"]["sessions"],
        );
    }
    let collapsed = shell.dump();
    j.guard(
        "the collapsed header shows the Lead's latest reply",
        replied && phase(&collapsed) == "closed",
        json!({ "phase": phase(&collapsed), "reply": lead(&d)["reply"] }),
    );
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_NEXT");
    let kept = lead(&shell.dump())["ask"].clone();
    j.guard(
        "the ask bar keeps what's typed while the dock is down",
        kept == json!("E2E_NEXT"),
        json!({ "ask": kept }),
    );

    j.step("the collapsed dock expands onto the Lead's transcript beside its panel");
    shell.clear_field();
    let expanded = shell.click("lead-dock-expand");
    let (open, d) = shell.wait(SETTLE, |d| {
        let rows = chat(d);
        phase(d) == "open" && painted(d, "lead-dock-panel") && asked(&rows) && answered(&rows)
    });
    let rows = chat(&d);
    j.guard(
        "expand grows the dock open on the Lead's own transcript",
        expanded && open,
        json!({ "phase": phase(&d), "asked": asked(&rows), "answered": answered(&rows) }),
    );
    // The tracked bounds sit inside the panel's top edge, so level tops put that edge above the board.
    let tops = ["lead-dock-panel", "board-page"].map(|id| shell.bounds_of(id).map(|b| b.top()));
    j.guard(
        "the open panel's top edge tucks under the title bar's, leaving one line",
        tops[0].is_some() && tops[0] == tops[1],
        json!({ "level": tops[0] == tops[1] }),
    );
    let split_anchors = ["lead-panel-running", "lead-panel-host", "lead-panel-edge"];
    let (hosted, d) = shell.wait(SETTLE, |d| {
        split_anchors.iter().all(|id| painted(d, id))
            && lead(d)["host"]["cores"].as_u64().is_some_and(|n| n > 0)
    });
    j.guard(
        "the panel shows Running and the host's stats",
        hosted,
        json!({ "host": lead(&d)["host"]["cores"].as_u64().is_some_and(|n| n > 0) }),
    );
    let anchors: Vec<(&str, bool)> = docked_anchors
        .iter()
        .map(|id| (*id, painted(&collapsed, id)))
        .chain(split_anchors.iter().map(|id| (*id, painted(&d, id))))
        .collect();
    j.guard(
        "the tour's six anchors paint while their surface shows",
        anchors.iter().all(|(_, on)| *on),
        json!(
            anchors
                .iter()
                .map(|(id, on)| json!({ "id": id, "painted": on }))
                .collect::<Vec<_>>()
        ),
    );

    j.step("the splitter widens the Lead panel");
    let before = lead(&shell.dump())["width"].as_f64();
    let dragged = drag_x(&mut shell, "lead-panel-edge", -80.0);
    let (widened, d) = shell.wait(SETTLE, |d| {
        lead(d)["width"].as_f64() == before.map(|w| w + 80.0)
    });
    j.guard(
        "dragging the edge left by 80 widens the panel by 80",
        dragged && widened,
        json!({ "before": before, "after": lead(&d)["width"] }),
    );

    j.step("Running lists the workstream the Lead drives");
    let driven = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Driven").await;
        let ws = text(&view, "/item/id");
        let has_token =
            || !env_var(&agent_env(&sandbox, &session), "HYPRLAYER_AGENT_TOKEN").is_empty();
        eventually(SETTLE, has_token).await;
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        mcp.initialize("2025-06-18").await;
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "E2E_DRIVEN",
                    "title": "driven",
                    "stage": "general",
                    "harness": "claude",
                    "workstream_id": ws,
                }),
            )
            .await;
        (ws, tool_text(&spawned))
    });
    let (ws, spawned) = driven;
    j.alias(&ws, "$WS");
    let running_row = format!("lead-running:{ws}");
    let (running, d) = shell.wait(SETTLE, |d| {
        lead(d)["running"] == json!([ws]) && painted(d, &running_row)
    });
    j.guard(
        "the driven workstream shows under Running",
        running,
        json!({ "running": lead(&d)["running"], "spawned": !spawned.is_empty() }),
    );

    j.step("the Running strip shows validate while a validator works, build while building resumes or overlaps, and never build for commit");
    let step_ws = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Strip steps").await;
        text(&view, "/item/id")
    });
    j.alias(&step_ws, "$STEP_WS");
    let mut step_mcp = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        mcp.initialize("2025-06-18").await;
        mcp
    });
    let builder_id = io.handle().block_on(async {
        let reply = step_mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "E2E_STRIP_BUILD",
                    "title": "strip builder",
                    "stage": "general",
                    "harness": "claude",
                    "workstream_id": step_ws,
                }),
            )
            .await;
        text(&parsed(&reply), "/sessionId")
    });
    j.alias(&builder_id, "$STRIP_BUILDER");
    let _ = io.handle().block_on(async {
        step_mcp
            .call(
                "wait_agent",
                json!({ "session_id": builder_id, "until": "idle", "timeout_ms": 30000 }),
            )
            .await
    });
    goal_stub::control(&sandbox, "hold", "1");
    let validator_id = io.handle().block_on(async {
        let reply = step_mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "/custom:review\n\nCheck strip workstream",
                    "title": "strip validator",
                    "stage": "validate",
                    "harness": "claude",
                    "workstream_id": step_ws,
                }),
            )
            .await;
        text(&parsed(&reply), "/sessionId")
    });
    j.alias(&validator_id, "$STRIP_VALIDATOR");
    let step_of = |d: &Value| lead(d)["runningSteps"][step_ws.as_str()].clone();
    let sessions_state = |shell: &mut Shell, checks: &[(&str, bool)]| {
        let deadline = std::time::Instant::now() + SETTLE;
        let expected: Vec<(String, bool)> = checks
            .iter()
            .map(|(id, working)| ((*id).to_string(), *working))
            .collect();
        while std::time::Instant::now() < deadline {
            shell.wait(Duration::from_millis(150), |_| false);
            let want = expected.clone();
            let matched = shell.nav(move |n, _, cx| {
                let rows = n.sessions.read(cx).last();
                want.iter().all(|(id, working)| {
                    rows.into_iter()
                        .flatten()
                        .any(|a| a.session.id == *id && a.session.working == *working)
                })
            });
            if matched {
                return true;
            }
        }
        false
    };
    let val_seen_working = sessions_state(&mut shell, &[(&validator_id, true)]);
    let (val_working, d_val) = shell.wait(SETTLE, |d| step_of(d) == json!("validate"));
    goal_stub::clear(&sandbox, "hold");

    let user_gen_id = io.handle().block_on(async {
        let (sess, _, stream, events) = client
            .start_stage_session_stream(
                step_ws.clone(),
                Stage::General,
                "E2E_PERSON_GENERAL".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start user general session");
        goal_stub::control_for(&sandbox, &sess.id, "slow", "");
        client
            .launch_and_converse(sess.id.clone())
            .await
            .expect("launch user general session");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        sess.id
    });
    j.alias(&user_gen_id, "$STRIP_USER_GEN");
    let user_gen_working =
        sessions_state(&mut shell, &[(&validator_id, true), (&user_gen_id, true)]);
    shell.next_frames(2);
    let user_gen_step = step_of(&shell.dump());
    goal_stub::clear(&sandbox, &format!("{user_gen_id}/slow"));
    let _ = io
        .handle()
        .block_on(client.interrupt_session(user_gen_id.clone()));
    let _ = sessions_state(&mut shell, &[(&validator_id, true), (&user_gen_id, false)]);

    goal_stub::control_for(&sandbox, &builder_id, "slow", "");
    let _ = io.handle().block_on(step_mcp.call(
        "message_agent",
        json!({ "session_id": builder_id, "text": "Fix while validator runs" }),
    ));
    let both_seen_working =
        sessions_state(&mut shell, &[(&validator_id, true), (&builder_id, true)]);
    let (both_working, d_both) = shell.wait(SETTLE, |d| step_of(d) == json!("build"));
    goal_stub::clear(&sandbox, &format!("{builder_id}/slow"));
    let _ = io
        .handle()
        .block_on(step_mcp.call("stop_agent", json!({ "session_id": builder_id })));
    let only_val_working =
        sessions_state(&mut shell, &[(&validator_id, true), (&builder_id, false)]);
    let (back_to_val, d_back_val) = shell.wait(SETTLE, |d| step_of(d) == json!("validate"));

    goal_stub::control(&sandbox, "release", "");
    let _ = io.handle().block_on(step_mcp.call(
        "wait_agent",
        json!({ "session_id": validator_id, "until": "idle", "timeout_ms": 30000 }),
    ));
    let _ = io.handle().block_on(step_mcp.call(
        "prompt_and_wait",
        json!({ "session_id": builder_id, "text": "Resume building after validation", "timeout_ms": 30000 }),
    ));
    let (reverted_build, d_reverted) = shell.wait(SETTLE, |d| step_of(d) == json!("build"));
    let board_column = io.handle().block_on(async {
        client
            .list_workstreams(project.clone(), false)
            .await
            .ok()
            .and_then(|list| list.into_iter().find(|w| w.item.id == step_ws))
            .map(|w| w.item.stage.as_str().to_string())
            .unwrap_or_default()
    });

    goal_stub::control(&sandbox, "hold", "1");
    let commit_id = io.handle().block_on(async {
        let reply = step_mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "Commit strip workstream",
                    "title": "strip commit",
                    "stage": "commit",
                    "harness": "claude",
                    "workstream_id": step_ws,
                }),
            )
            .await;
        text(&parsed(&reply), "/sessionId")
    });
    j.alias(&commit_id, "$STRIP_COMMIT");
    let commit_working = sessions_state(&mut shell, &[(&commit_id, true)]);
    shell.next_frames(2);
    let (commit_step_ok, d_commit) =
        shell.wait(Duration::from_secs(5), |d| step_of(d) == json!("validate"));
    goal_stub::clear(&sandbox, "hold");
    goal_stub::control(&sandbox, "release", "");
    let _ = io.handle().block_on(step_mcp.call(
        "wait_agent",
        json!({ "session_id": commit_id, "until": "idle", "timeout_ms": 30000 }),
    ));

    j.guard(
        "Running shows validate for a working validator even while a person's General chat works, build when Lead building overlaps or resumes after validation, and validate (not build) for a working commit agent",
        val_seen_working
            && val_working
            && user_gen_working
            && user_gen_step == json!("validate")
            && both_seen_working
            && both_working
            && only_val_working
            && back_to_val
            && reverted_build
            && board_column == "implement"
            && commit_working
            && commit_step_ok,
        json!({
            "valWorking": step_of(&d_val),
            "userGeneralStep": user_gen_step,
            "bothWorking": step_of(&d_both),
            "backToVal": step_of(&d_back_val),
            "revertedBuild": step_of(&d_reverted),
            "storedStage": board_column,
            "commitWorking": commit_working,
            "commitStep": step_of(&d_commit),
        }),
    );
    let _ = io.handle().block_on(j.call(
        &client,
        Request::ArchiveWorkstream {
            id: step_ws.clone(),
            skip_scripts: true,
        },
    ));
    shell.wait(SETTLE, |d| lead(d)["running"] == json!([ws]));
    drop(step_mcp);

    j.step("Remote Control turns on and Copy link records its link");
    let toggled = shell.click("lead-dock-panel-remote");
    let (linked, _) = shell.wait(SETTLE, |d| {
        lead(d)["remoteUrl"] == json!(REMOTE_URL) && painted(d, "lead-dock-panel-copy")
    });
    let copied = shell.click("lead-dock-panel-copy");
    let d = shell.dump();
    // The effects recorder holds every copy in a test.
    let clipboard: Vec<&Value> = d["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == "copy")
        .map(|e| &e["text"])
        .collect();
    j.guard(
        "Copy link records the Remote Control link through the seam",
        toggled && linked && copied && clipboard == [&json!(REMOTE_URL)],
        json!({
            "url": lead(&d)["remoteUrl"],
            "clipboard": clipboard,
            "toast": d["shell"]["toast"]["message"],
        }),
    );

    j.step("minimize returns to the collapsed dock");
    let minimized = shell.click("lead-dock-minimize");
    let (closed, d) = shell.wait(SETTLE, |d| {
        phase(d) == "closed" && !painted(d, "lead-dock-panel") && painted(d, "lead-dock-header")
    });
    j.guard(
        "the dock shrinks back to its header and ask bar",
        minimized && closed,
        json!({ "phase": phase(&d) }),
    );

    j.step("Esc in the Lead's composer interrupts a running turn, and with none running minimizes the dock");
    let expanded = shell.click("lead-dock-expand");
    let (open, _) = shell.wait(SETTLE, |d| {
        phase(d) == "open" && painted(d, "composer:input")
    });
    goal_stub::control_for(&sandbox, &session, "slow", "");
    let asked = io
        .handle()
        .block_on(client.send_user_message(
            session.clone(),
            "E2E_SLOW".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (busy, _) = shell.wait(SETTLE, |d| lead(d)["busy"] == json!(true));
    goal_stub::clear(&sandbox, &format!("{session}/slow"));
    let focused = shell.click("composer:input");
    shell.key("escape");
    let (stopped, d) = shell.wait(SETTLE, |d| lead(d)["busy"] == json!(false));
    let stdin = sandbox
        .root
        .join("goal-control")
        .join(&session)
        .join("stdin.log");
    let interrupts = std::fs::read_to_string(stdin)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(r#""subtype":"interrupt""#))
        .count();
    j.guard(
        "with a turn running, Esc interrupts it and the dock stays open",
        expanded
            && open
            && asked
            && busy
            && focused
            && stopped
            && interrupts == 1
            && phase(&d) == "open",
        json!({ "busy": busy, "stopped": stopped, "interrupts": interrupts, "phase": phase(&d) }),
    );
    shell.key("escape");
    let (closed, d) = shell.wait(SETTLE, |d| phase(d) == "closed");
    j.guard(
        "with none running, Esc minimizes the dock",
        closed && painted(&d, "lead-dock-header"),
        json!({ "phase": phase(&d) }),
    );

    shell.resize(1180.0, 800.0);

    j.step("an agent's PTY spawn opens a background tab here; closed, the sessions button lists it, and one spawned while the link was down is adopted on reconnect");
    let pty_claude = stage_pty_hook_claude(&sandbox, env!("CARGO_BIN_EXE_pty_hook_claude"));
    io.handle().block_on(async {
        set_engine(&mut j, &client, "claude-code", &pty_claude, &[]).await;
        update_settings(&mut j, &client, |s| s.multiplexer.enabled = true).await;
    });
    // The server announces no settings change, so the shell re-reads as its own Settings save does.
    shell.nav(|n, _, cx| n.services.settings.update(cx, |s, cx| s.refresh(cx)));
    // A Lead's agents run in other workstreams; this one is shown, so its tabs are this desktop's.
    let driven_row = format!("workstreams:{ws}");
    let shown_ws = shell.wait(SETTLE, |d| painted(d, &driven_row)).0
        && shell.click(&driven_row)
        && shell
            .wait(SETTLE, |d| d["shell"]["route"]["workstream"] == ws.as_str())
            .0;
    let mut mcp = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        mcp.initialize("2025-06-18").await;
        mcp
    });
    let spawn = |mcp: &mut McpDriver, prompt: &str| {
        let reply = io.handle().block_on(mcp.call(
            "spawn_agent",
            json!({ "prompt": prompt, "title": prompt, "workstream_id": ws }),
        ));
        parsed(&reply)
    };
    // Read before the spawn: an unhooked agent publishes no change, so only an open re-reads.
    let primed = shell.click("status-sessions")
        && shell
            .wait(SETTLE, |d| d["extras"]["sessions"]["open"] == true)
            .0;
    shell.key("escape");
    let before = shell.dump()["shell"]["tabs"]["panes"][0]["active"].clone();
    let first = spawn(&mut mcp, "E2E_PTY_ONE");
    let terminal = text(&first, "/terminalId");
    j.alias(&terminal, "$PTY_ONE");
    let attach = format!("attach@{terminal}");
    let (adopted, d) = shell.wait(SETTLE, |d| tab_keys(d).contains(&attach));
    j.guard(
        "the spawned PTY agent's tab opens behind the shown one",
        shown_ws
            && !terminal.is_empty()
            && first.get("sessionId").is_none()
            && adopted
            && d["shell"]["tabs"]["panes"][0]["active"] == before,
        json!({
            "terminal": !terminal.is_empty(),
            "hasSessionId": first.get("sessionId").is_some(),
            "adopted": adopted,
            "focusKept": d["shell"]["tabs"]["panes"][0]["active"] == before,
        }),
    );
    // `persistTab`'s `adoptPtyTitle`: the title the spawn gave the PTY reaches its tab.
    let (titled, d) = shell.wait(SETTLE, |d| {
        tab_title(d, &attach).as_deref() == Some("E2E_PTY_ONE")
    });
    j.guard(
        "the background tab takes the title its spawn gave the PTY, not its engine's id",
        titled,
        json!({ "title": tab_title(&d, &attach) }),
    );
    let shown = shell.chord("tab.selectLast").1
        && shell
            .wait(SETTLE, |d| active_key(d) == Some(attach.as_str()))
            .0;
    let closed = shown && shell.chord("tab.close").1;
    let (gone, _) = shell.wait(SETTLE, |d| !tab_keys(d).contains(&attach));
    let listed_key = format!("pty:{terminal}");
    let listed_row = |d: &Value| {
        d["extras"]["sessions"]["current"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["key"] == listed_key.as_str()))
    };
    let opened = shell.click("status-sessions");
    let (listed, _) = shell.wait(SETTLE, |d| {
        listed_row(d) && painted(d, &format!("sessions:{listed_key}"))
    });
    shell.key("escape");
    j.guard(
        "closed here, it detaches and the sessions button lists it as a running agent",
        primed && shown && closed && gone && opened && listed,
        json!({ "primed": primed, "closed": closed && gone, "listed": listed }),
    );
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let second = spawn(&mut mcp, "E2E_PTY_TWO");
    let missed = text(&second, "/terminalId");
    j.alias(&missed, "$PTY_TWO");
    // `adoptSpawned` adopts an agent's PTY whose session ended, listed while its process lives on.
    let third = spawn(&mut mcp, "E2E_PTY_THREE");
    let ended = text(&third, "/terminalId");
    j.alias(&ended, "$PTY_THREE");
    let listed_state = |io: &Io, id: &str| {
        io.handle()
            .block_on(client.list_pty_agents(Some(ws.clone())))
            .unwrap_or_default()
            .into_iter()
            .find(|a| a.terminal_id == id)
            .map(|a| a.state)
    };
    let quit = io
        .handle()
        .block_on(client.terminal_write(ended.clone(), hyprlayer_e2e::keystrokes("end\r")))
        .is_ok();
    let deadline = std::time::Instant::now() + SETTLE;
    while listed_state(&io, &ended) != Some(PtyAgentState::Exited)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(200));
    }
    let exited = listed_state(&io, &ended) == Some(PtyAgentState::Exited);
    shell.link().cut(false);
    let missed_key = format!("attach@{missed}");
    let (caught_up, d) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected" && tab_keys(d).contains(&missed_key)
    });
    j.guard(
        "a reconnect adopts the one spawned while the link was down, and not the one closed here",
        lost && !missed.is_empty() && caught_up && !tab_keys(&d).contains(&attach),
        json!({ "lost": lost, "adopted": caught_up, "closedStaysClosed": !tab_keys(&d).contains(&attach) }),
    );
    let ended_key = format!("attach@{ended}");
    let (kept, _) = shell.wait(SETTLE, |d| tab_keys(d).contains(&ended_key));
    let relaunched = listed_state(&io, &ended) != Some(PtyAgentState::Exited);
    j.guard(
        "it adopts the one that exited meanwhile too, without relaunching it",
        quit && exited && kept && !relaunched,
        json!({ "exited": exited, "adopted": kept, "relaunched": relaunched }),
    );
    let pty_val_ws = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "PTY validate").await;
        text(&view, "/item/id")
    });
    j.alias(&pty_val_ws, "$PTY_VAL_WS");
    let pty_val_term = io.handle().block_on(async {
        let reply = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "/custom:check\n\nCheck PTY strip",
                    "title": "pty validator",
                    "stage": "validate",
                    "workstream_id": pty_val_ws,
                }),
            )
            .await;
        text(&parsed(&reply), "/terminalId")
    });
    j.alias(&pty_val_term, "$PTY_VAL");
    let pty_val_stdin = launch_log(&sandbox, &pty_val_term).join("stdin.log");
    let pty_val_working = io.handle().block_on(async {
        eventually(SETTLE, || {
            std::fs::read_to_string(&pty_val_stdin)
                .unwrap_or_default()
                .contains("\x1b[201~")
        })
        .await;
        let _ = client
            .terminal_write(pty_val_term.clone(), hyprlayer_e2e::keystrokes("\rhold\r"))
            .await;
        let deadline = std::time::Instant::now() + SETTLE;
        while std::time::Instant::now() < deadline {
            let busy = client
                .list_pty_agents(Some(pty_val_ws.clone()))
                .await
                .unwrap_or_default()
                .into_iter()
                .any(|a| a.terminal_id == pty_val_term && a.state == PtyAgentState::Working);
            if busy {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    });
    let (pty_val_step, d_pty_val) = shell.wait(SETTLE, |d| {
        lead(d)["runningSteps"][pty_val_ws.as_str()] == json!("validate")
    });
    let _ = io.handle().block_on(j.call(
        &client,
        Request::ArchiveWorkstream {
            id: pty_val_ws.clone(),
            skip_scripts: true,
        },
    ));
    j.guard(
        "a working validate PTY agent shows validate in the Lead's Running strip",
        !pty_val_term.is_empty() && pty_val_working && pty_val_step,
        json!({
            "working": pty_val_working,
            "step": lead(&d_pty_val)["runningSteps"][pty_val_ws.as_str()],
        }),
    );
    io.handle().block_on(update_settings(&mut j, &client, |s| {
        s.multiplexer.enabled = false;
    }));

    j.step("an agent's notify_user and request_attention post under its workstream, an ask posts only from a session no tab streams, and the Lead's note still reaches the strip");
    let child = serde_json::from_str::<Value>(&spawned)
        .map(|v| text(&v, "/sessionId"))
        .unwrap_or_default();
    j.alias(&child, "$DRIVEN_SESSION");
    let pair = |title: &str, body: &str| (title.to_string(), body.to_string());
    let (mut lead_mcp, mut child_mcp, watched) = io.handle().block_on(async {
        let has_token =
            || !env_var(&agent_env(&sandbox, &child), "HYPRLAYER_AGENT_TOKEN").is_empty();
        eventually(SETTLE, has_token).await;
        let mut lead_mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        lead_mcp.initialize("2025-06-18").await;
        let mut child_mcp = McpDriver::start(&agent_env(&sandbox, &child), false);
        child_mcp.initialize("2025-06-18").await;
        let watched = lead_mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "E2E_WATCHED",
                    "title": "watched",
                    "stage": "general",
                    "harness": "claude",
                    "workstream_id": ws,
                }),
            )
            .await;
        let watched = serde_json::from_str::<Value>(&tool_text(&watched))
            .map(|v| text(&v, "/sessionId"))
            .unwrap_or_default();
        (lead_mcp, child_mcp, watched)
    });
    j.alias(&watched, "$WATCHED_SESSION");
    let from = notified(&shell.dump()).len();
    io.handle().block_on(async {
        child_mcp
            .call(
                "notify_user",
                json!({ "title": "Build finished", "body": "tests pass" }),
            )
            .await;
        child_mcp
            .call("request_attention", json!({ "reason": "pick a database" }))
            .await;
    });
    let (both, d) = shell.wait(SETTLE, |d| notified(d).len() >= from + 2);
    let posted = notified_since(&d, from);
    j.guard(
        "notify_user and request_attention each post once, titled with the workstream",
        both && posted
            == [
                pair("Driven: Build finished", "tests pass"),
                pair("Driven: driven needs you", "pick a database"),
            ],
        json!({ "posted": posted }),
    );

    // An agent-spawned session's ask is announced to every desktop; none streams this one.
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &child, "ask", "");
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            child.clone(),
            format!("E2E_ASK_UNSEEN\n{}", "\nline\n".repeat(80)),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
    let posted = notified_since(&d, from);
    j.guard(
        "an ask from a session no tab streams posts its workstream's needs-you naming its agent",
        sent && told && posted == [pair("Driven: driven needs permission", "Bash · echo hi")],
        json!({ "posted": posted }),
    );

    j.step("clicked while another app is in front, that notification brings the window forward at the ask, even in a chat scrolled up");
    let allow = |d: &Value| {
        let rid = d["session"]["pendingPermission"]["requestId"].as_str();
        format!("permission:{}:allow", rid.unwrap_or_default())
    };
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(false);
    let target = shell.click_notification("Driven: driven needs permission");
    let (opened, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(child) && painted(d, &allow(d))
    });
    shell.next_frames(3);
    let raised = shell.is_active();
    let follows = |shell: &mut Shell| shell.dump()["session"]["following"] == true;
    let mut following = vec![follows(&mut shell)];
    let seen = shell.on_screen(&allow(&d), "transcript");
    shell.chord("session.scrollTop");
    shell.next_frames(3);
    let hidden = !shell.on_screen(&allow(&d), "transcript");
    shell.set_active(false);
    shell.click_notification("Driven: driven needs permission");
    shell.wait(PAINT, |_| false);
    let back = shell.is_active() && shell.on_screen(&allow(&d), "transcript");
    following.push(follows(&mut shell));
    let tabs = tab_keys(&shell.dump())
        .iter()
        .filter(|k| **k == child)
        .count();
    shell.press_key("tab");
    shell.press_key("enter");
    let (answered, _) = shell.wait(SETTLE, |d| d["session"]["pendingPermission"].is_null());
    shell.next_frames(2);
    following.push(follows(&mut shell));
    shell.type_text("E2E_NEXT");
    let typed = shell.dump()["session"]["composer"]["text"].clone();
    shell.clear_field();
    let ignored = shell.click_dismisses("Driven: driven needs permission");
    shell.click_notification("Driven: Build finished");
    let (finished, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(child) && painted(d, "composer:input")
    });
    let finished = finished && shell.is_active();
    shell.next_frames(3);
    shell.type_text("E2E_LATE");
    let late = shell.dump()["session"]["composer"]["text"].clone();
    shell.clear_field();
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.set_active(false);
    shell.click_notification("Driven: driven needs permission");
    let (unsure, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws));
    let unsure = lost && unsure && shell.is_active();
    shell.link().cut(false);
    shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected"
    });
    j.guard(
        "clicked once the ask is answered, it changes no page and raises no window; a finished notice still opens with the keyboard in the composer, and with the link down the ask's opens too",
        ignored && finished && late == "E2E_LATE" && unsure,
        json!({ "ignored": ignored, "finished": finished, "typed": late, "linkDown": unsure }),
    );
    j.guard(
        "the chat follows its end after the click, after a click on it scrolled up, and after the answer",
        following == [true; 3],
        json!({ "following": following }),
    );
    j.guard(
        "the ask is on screen with the keyboard on it, in one tab; answering it gives the keyboard back to the composer",
        opened && raised && seen && hidden && back && tabs == 1 && answered && typed == "E2E_NEXT",
        json!({ "target": target, "opened": opened, "raised": raised, "seen": seen, "hidden": hidden, "back": back, "tabs": tabs, "answered": answered, "typed": typed }),
    );

    let (ws_tab, watched_key) = (ws.clone(), watched.clone());
    shell.nav(move |n, _, cx| {
        n.open_tab(&ws_tab, TabSpec::keyed(SESSION, watched_key, "watched"), cx)
    });
    shell.set_active(true);
    let (streaming, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(watched) && d["session"]["state"].is_string()
    });
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &watched, "ask", "");
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            watched.clone(),
            "E2E_ASK_SEEN".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (asking, _) = shell.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    // The announcement trails the ask; give it the time the unstreamed one took.
    let (posted_any, d) = shell.wait(Duration::from_secs(3), |d| notified(d).len() > from);
    let quiet = notified_since(&d, from);
    j.guard(
        "an ask from the session the shown tab streams posts nothing",
        streaming && sent && asking && !posted_any && quiet.is_empty(),
        json!({ "posted": quiet }),
    );

    let from = notified(&shell.dump()).len();
    io.handle().block_on(async {
        lead_mcp
            .call(
                "notify_user",
                json!({ "title": "Lead says", "body": "look here" }),
            )
            .await;
    });
    let (noted, d) = shell.wait(SETTLE, |d| {
        lead(d)["note"] == json!({ "title": "Lead says", "body": "look here" })
            && notified(d).len() > from
    });
    let posted = notified_since(&d, from);
    j.guard(
        "the Lead's own notify_user reaches the dock's strip and posts once",
        noted
            && matches!(posted.as_slice(), [(title, body)] if title == "demo Lead says" && body == "look here"),
        json!({ "note": lead(&d)["note"], "posted": posted }),
    );

    j.step(
        "a Lead's question, clicked while another app is in front, opens the panel at the question",
    );
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(false);
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &session, "ask-question", "");
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            session.clone(),
            "E2E_LEAD_ASKS".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
    goal_stub::clear_for(&sandbox, &session, "ask-question");
    let posted = notified_since(&d, from);
    let title = posted.first().map(|(t, _)| t.clone()).unwrap_or_default();
    let target = shell.click_notification(&title);
    let option = |d: &Value| {
        (d["painted"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .find(|p| p.starts_with("question:") && p.ends_with(":option:0"))
            .map(str::to_string)
    };
    let (opened, d) = shell.wait(SETTLE, |d| phase(d) == "open" && option(d).is_some());
    let on_board = d["shell"]["route"]["project"] == json!(project)
        && d["shell"]["route"]["workstream"].is_null();
    let raised = shell.is_active();
    shell.press_key("tab");
    shell.press_key("enter");
    let submit = option(&d)
        .map(|o| o.replace("option:0", "submit"))
        .unwrap_or_default();
    shell.click(&submit);
    let (answered, _) = shell.wait(SETTLE, |d| option(d).is_none());
    j.guard(
        "the notification says what the Lead asks, and the click raises the window on the board with the panel open and the keyboard on the question",
        sent && told && opened && on_board && raised && answered
            && matches!(posted.as_slice(), [(title, body)] if title == "demo Lead has a question" && body == "Ship it?"),
        json!({ "posted": posted, "target": target["about"]["kind"], "opened": opened, "onBoard": on_board, "raised": raised, "answered": answered }),
    );
    j.step("a goal cancelled from the Lead's panel goes back to the panel, with the text it was opened from");
    let drafted = |d: &Value| lead(d)["composer"].clone();
    let lead_ws = (io.handle().block_on(client.list_leads()))
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == project)
        .and_then(|l| l.workstream_id)
        .expect("the Lead's workstream");
    // WHY: with no tab left there, closing the goal's own tab already lands on the panel.
    let doc_ws = lead_ws.clone();
    shell.nav(move |n, _, cx| n.open_tab(&doc_ws, TabSpec::keyed(DOC, "notes.md", "Notes"), cx));
    shell.wait(SETTLE, |d| !d["shell"]["route"]["workstream"].is_null());
    let board = project.clone();
    shell.nav(move |n, window, cx| n.open_lead(&board, window, cx));
    shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"].is_null());
    if phase(&shell.dump()) != "open" {
        shell.click("lead-dock-expand");
        shell.wait(SETTLE, |d| phase(d) == "open");
    }
    shell.wait(SETTLE, |d| painted(d, "composer:goal"));
    shell.click("composer:input");
    shell.type_text("Count to three");
    shell.click("composer:goal");
    let (form, _) = shell.wait(SETTLE, |d| painted(d, "goal-condition"));
    shell.type_text("!");
    shell.click("goal-cancel");
    let (back, d) = shell.wait(SETTLE, |d| {
        phase(d) == "open"
            && d["shell"]["route"]["workstream"].is_null()
            && painted(d, "composer:goal")
    });
    let kept = drafted(&d);
    shell.clear_field();
    j.guard(
        "what is typed next lands in the form, and Cancel shows the Lead's chat again with all of it",
        form && back && kept == "Count to three!",
        json!({ "form": form, "back": back, "text": kept }),
    );
    shell.nav(move |n, _, cx| n.open_tab(&lead_ws, TabSpec::keyed(DOC, "notes.md", "Notes"), cx));
    shell.wait(SETTLE, |d| !d["shell"]["route"]["workstream"].is_null());
    shell.chord("tab.close");
    shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"].is_null());
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| phase(d) == "closed");

    j.step("a click on a notification an older version posted opens its workstream");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let old = Target::from_id(&format!("hyprlayer:17:ws:{ws}")).expect("main's notification id");
    notify::click(old);
    let (opened, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws));
    j.guard(
        "its id names no agent, so the workstream opens",
        opened,
        json!({ "opened": opened }),
    );
    let (ws_tab, watched_key) = (ws.clone(), watched.clone());
    shell.nav(move |n, _, cx| {
        n.open_tab(&ws_tab, TabSpec::keyed(SESSION, watched_key, "watched"), cx)
    });
    shell.wait(SETTLE, |d| d["session"]["id"] == json!(watched));
    io.handle().block_on(async {
        for id in [child, watched.clone()] {
            let _ = client.kill_session(id).await;
        }
    });
    let (settled, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(watched)
            && d["session"]["state"] == "killed"
            && d["session"]["pendingPermission"].is_null()
    });
    let gone = shell.click_dismisses("Driven: driven needs permission");
    shell.set_active(true);
    j.guard(
        "a click on the notification of an agent that ended only dismisses it",
        gone,
        json!({ "ignored": gone }),
    );
    j.guard(
        "killed, the shown session's tab ends and drops its ask",
        settled,
        json!({ "state": d["session"]["state"], "ask": d["session"]["pendingPermission"] }),
    );

    j.step("after a relaunch, an ask from an agent the person started posts once whether or not its chat was opened, and so does the Lead's question before its panel was");
    shell.set_active(true);
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(true);
    let own_ws = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Own"));
    let own_ws = text(&own_ws, "/item/id");
    j.alias(&own_ws, "$OWN");
    // WHY: a second notice for the same ask would trail the first.
    let posts = |shell: &mut Shell, from: usize| {
        shell.wait(SETTLE, |d| notified(d).len() > from);
        shell.wait(Duration::from_secs(2), |_| false);
        notified_since(&shell.dump(), from)
    };
    let from = notified(&shell.dump()).len();
    let own = io.handle().block_on(async {
        let (sess, _, stream, events) = client
            .start_stage_session_stream(
                own_ws.clone(),
                Stage::General,
                "E2E_OWN".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start the person's session");
        goal_stub::control_for(&sandbox, &sess.id, "ask", "");
        client
            .launch_and_converse(sess.id.clone())
            .await
            .expect("launch the person's session");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        sess.id
    });
    j.alias(&own, "$OWN_SESSION");
    let unopened = posts(&mut shell, from);
    let (tab_ws, tab_key) = (own_ws.clone(), own.clone());
    shell.nav(move |n, _, cx| n.open_tab(&tab_ws, TabSpec::keyed(SESSION, tab_key, "own"), cx));
    let (asking, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(own) && painted(d, &allow(d))
    });
    shell.click(&allow(&d));
    let (settled, _) = shell.wait(SETTLE, |d| {
        d["session"]["pendingPermission"].is_null() && d["session"]["streaming"] == false
    });
    let ask_again = |marker: &str| {
        io.handle()
            .block_on(client.send_user_message(
                own.clone(),
                marker.into(),
                Vec::new(),
                None,
                None,
                None,
            ))
            .is_ok()
    };
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let from = notified(&shell.dump()).len();
    let sent = ask_again("E2E_OWN_AGAIN");
    let opened = posts(&mut shell, from);
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &session, "ask-question", "");
    let lead_sent = io
        .handle()
        .block_on(client.send_user_message(
            session.clone(),
            "E2E_LEAD_UNOPENED".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let lead_posts = posts(&mut shell, from);
    goal_stub::clear_for(&sandbox, &session, "ask-question");
    let title = lead_posts
        .first()
        .map(|(t, _)| t.clone())
        .unwrap_or_default();
    shell.click_notification(&title);
    let (_, d) = shell.wait(SETTLE, |d| option(d).is_some());
    let picked = option(&d).unwrap_or_default();
    shell.click(&picked);
    shell.click(&picked.replace("option:0", "submit"));
    let (answered, _) = shell.wait(SETTLE, |d| option(d).is_none());
    let _ = io.handle().block_on(client.kill_session(own.clone()));
    let own_ask = |body: &str| [pair("Own: Goal E2E needs permission", body)];
    j.guard(
        "each ask posts exactly one notice: the chat never opened, the chat open but out of view, the Lead's panel never opened",
        unopened == own_ask("Bash · echo hi")
            && asking
            && settled
            && sent
            && opened == own_ask("Bash · echo hi")
            && lead_sent
            && answered
            && matches!(lead_posts.as_slice(), [(title, body)] if title == "demo Lead has a question" && body == "Ship it?"),
        json!({ "unopened": unopened, "asking": asking, "settled": settled, "opened": opened, "lead": lead_posts, "answered": answered }),
    );

    let begin = |prompt: &str| {
        io.handle().block_on(async {
            let (sess, _, stream, events) = client
                .start_stage_session_stream(
                    own_ws.clone(),
                    Stage::General,
                    prompt.into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..Default::default()
                    },
                )
                .await
                .expect("start a session");
            goal_stub::control_for(&sandbox, &sess.id, "ask", "");
            client
                .launch_and_converse(sess.id.clone())
                .await
                .expect("launch the session");
            let _ = client.cancel_stream(stream).await;
            drop(events);
            sess.id
        })
    };
    let open_ask = |id: &str| {
        io.handle().block_on(async {
            for _ in 0..300 {
                let page = client
                    .list_session_turns(id.to_string(), LogCursor::Tail, 1)
                    .await
                    .expect("read the session");
                let asked = page.open_request_ids.and_then(|open| open.first().cloned());
                if let Some(asked) = asked {
                    return asked;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the session never asked");
        })
    };
    let kill = |ids: Vec<String>| {
        io.handle().block_on(async {
            for id in ids {
                let _ = client.kill_session(id).await;
            }
        })
    };
    j.step("an ask that comes before the app has read its lists or its settings posts once they land, unless it was answered first");
    for (read, command) in [
        ("workstreams", "list_all_workstreams"),
        ("settings", "get_bootstrap"),
    ] {
        shell.link().hold_requests(command);
        shell = shell.reopen(&io, &sandbox);
        shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
        shell.nav(|n, _, cx| n.go(Route::Home, cx));
        shell.set_active(true);
        let from = notified(&shell.dump()).len();
        let (waits, answered) = (begin("E2E_EARLY"), begin("E2E_ANSWERED"));
        j.alias(&waits, format!("$EARLY_{read}"));
        j.alias(&answered, format!("$ANSWERED_{read}"));
        open_ask(&waits);
        let request = open_ask(&answered);
        shell.wait(Duration::from_secs(2), |_| false);
        let early = notified_since(&shell.dump(), from);
        io.handle()
            .block_on(client.respond_permission(answered.clone(), request, true, None))
            .expect("answer the second ask");
        shell.link().release_requests();
        let late = posts(&mut shell, from);
        shell.click_notification("Own: Goal E2E needs permission");
        let (landed, _) = shell.wait(SETTLE, |d| d["session"]["id"] == json!(waits));
        shell.nav(|n, _, cx| n.go(Route::Home, cx));
        kill(vec![waits, answered]);
        j.guard(
            &format!("its {read} unread, nothing posts; read, only the ask still open does"),
            early.is_empty() && late == own_ask("Bash · echo hi") && landed,
            json!({ "early": early, "late": late, "landed": landed }),
        );
    }

    j.step("an ask from a session with no name yet waits a moment for it");
    goal_stub::control(&sandbox, "hold-title", "");
    let from = notified(&shell.dump()).len();
    let named = begin("E2E_NAMED_LATE");
    j.alias(&named, "$NAMED_LATE");
    open_ask(&named);
    shell.wait(Duration::from_secs(1), |_| false);
    let early = notified_since(&shell.dump(), from);
    goal_stub::clear(&sandbox, "hold-title");
    let late = posts(&mut shell, from);
    j.guard(
        "it posts once, with the name",
        early.is_empty() && late == own_ask("Bash · echo hi"),
        json!({ "early": early, "late": late }),
    );
    goal_stub::control(&sandbox, "hold-title", "");
    let from = notified(&shell.dump()).len();
    let unnamed = begin("E2E_NEVER_NAMED");
    j.alias(&unnamed, "$NEVER_NAMED");
    let never = posts(&mut shell, from);
    goal_stub::clear(&sandbox, "hold-title");
    kill(vec![named, unnamed]);
    j.guard(
        "a name that never comes doesn't hold it back",
        never
            == [pair(
                "Own: general session needs permission",
                "Bash · echo hi",
            )],
        json!({ "posted": never }),
    );

    let start_goal = |condition: &str| Request::StartGoal {
        request: StartGoalRequest {
            target: GoalTarget::NewSession {
                workstream_id: own_ws.clone(),
                stage: Stage::General,
                harness: Some(Harness::Claude),
                model: None,
                effort: None,
                permission_mode: None,
                attached_docs: vec![],
            },
            spec: GoalSpec {
                condition: condition.into(),
                work_prompt: "Work toward the goal.".into(),
                source: GoalSource::Composer,
                source_ref: None,
                source_phase: None,
                checks: vec![GoalCheck::Command {
                    command: file_exists("never.txt"),
                    timeout_secs: 60,
                    label: None,
                    cwd: None,
                    phases: vec![],
                }],
                limits: GoalLimits {
                    max_iterations: 5,
                    max_cost_usd: Some(10.0),
                    max_tokens: None,
                    max_active_secs: 3600,
                },
            },
        },
    };
    j.step("an ask in a turn another desktop drives posts only there, and everywhere once that desktop is gone");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    // WHY: a dropped client's reader keeps its socket open until its own runtime ends.
    let there = tokio::runtime::Runtime::new().expect("the other desktop's runtime");
    let other = there.block_on(async {
        let other = server.connect().await;
        j.call(
            &other,
            Request::AnnounceClient {
                client_id: "desktop-b".into(),
                device: "device-b".into(),
                capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
            },
        )
        .await
        .expect("announce the other desktop");
        other
    });
    let start = |prompt: &str| {
        io.handle().block_on(async {
            let (sess, _, stream, events) = other
                .start_stage_session_stream(
                    own_ws.clone(),
                    Stage::General,
                    prompt.into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..Default::default()
                    },
                )
                .await
                .expect("start the other desktop's session");
            let _ = other.cancel_stream(stream).await;
            drop(events);
            sess.id
        })
    };
    let run = |id: &str| {
        io.handle()
            .block_on(other.launch_and_converse(id.to_string()))
            .is_ok()
    };
    let (theirs, gone) = (start("E2E_THEIRS"), start("E2E_GONE"));
    j.alias(&theirs, "$THEIRS");
    j.alias(&gone, "$GONE");
    goal_stub::control_for(&sandbox, &theirs, "ask", "");
    goal_stub::control_for(&sandbox, &gone, "ask", "");
    goal_stub::control_for(&sandbox, &gone, "hold", "");
    let from = notified(&shell.dump()).len();
    let ran = run(&theirs);
    let waiting = io.handle().block_on(eventually(SETTLE, || {
        goal_stub::turns(&sandbox, &theirs) == 1
    }));
    shell.wait(Duration::from_secs(4), |_| false);
    let elsewhere = notified_since(&shell.dump(), from);
    let ran_gone = run(&gone);
    let held = io.handle().block_on(eventually(SETTLE, || {
        goal_stub::turns(&sandbox, &gone) == 1
    }));
    let from = notified(&shell.dump()).len();
    drop(other);
    there.shutdown_timeout(Duration::from_secs(5));
    let inherited = posts(&mut shell, from);
    let from = notified(&shell.dump()).len();
    goal_stub::control(&sandbox, "release", "");
    let left = posts(&mut shell, from);
    let asks = (io.handle())
        .block_on(client.list_session_turns(gone.clone(), LogCursor::Tail, 1))
        .map_or(0, |page| page.open_asks.len());
    io.handle().block_on(async {
        for id in [theirs, gone] {
            let _ = client.kill_session(id).await;
        }
    });
    j.guard(
        "nothing posts here while the other desktop is connected; with it gone its open ask posts once, and so does the next",
        ran && waiting
            && elsewhere.is_empty()
            && inherited == own_ask("Bash · echo hi")
            && ran_gone
            && held
            && left.len() == 1
            && left[0].1 == "Bash · echo hi",
        json!({ "ran": ran, "asked": waiting, "whileDriven": elsewhere, "ranGone": ran_gone, "held": held, "asksOnceGone": asks, "leftOpen": inherited, "onceGone": left }),
    );

    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let from = notified(&shell.dump()).len();
    goal_stub::control(&sandbox, "ask", "");
    let started = io
        .handle()
        .block_on(j.call(&client, start_goal("E2E_GOAL_ASKS")));
    let goal: Goal =
        serde_json::from_value(started.expect("start_goal")).expect("start_goal answers a goal");
    j.alias(&goal.id, "$OWN_GOAL");
    j.alias(&goal.session_id, "$OWN_GOAL_SESSION");
    let goal_unopened = posts(&mut shell, from);
    let (tab_ws, tab_key) = (own_ws.clone(), goal.session_id.clone());
    shell.nav(move |n, _, cx| n.open_tab(&tab_ws, TabSpec::keyed(SESSION, tab_key, "goal"), cx));
    let (goal_asking, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(goal.session_id) && painted(d, &allow(d))
    });
    let request = text(&d, "/session/pendingPermission/requestId");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let from = notified(&shell.dump()).len();
    let allowed = io
        .handle()
        .block_on(client.respond_permission(goal.session_id.clone(), request, true, None))
        .is_ok();
    let goal_opened = posts(&mut shell, from);
    goal_stub::clear(&sandbox, "ask");
    let _ = io.handle().block_on(client.stop_goal(goal.id.clone()));
    let _ = io
        .handle()
        .block_on(client.kill_session(goal.session_id.clone()));
    j.guard(
        "a running goal's ask posts one notice with its command: its chat never opened, then open but out of view",
        goal_unopened == own_ask("Bash · echo hi")
            && goal_asking
            && allowed
            && goal_opened == own_ask("Bash · echo hi"),
        json!({ "unopened": goal_unopened, "asking": goal_asking, "allowed": allowed, "opened": goal_opened }),
    );

    j.step("a server too old to announce a goal's ask still gets it one notice, its chat never opened or out of view");
    shell.link().hide_features(&["ask_notices"]);
    shell
        .link()
        .replace_text("\"uiRequested\"", "\"uiRequestX\"");
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.set_active(true);
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let from = notified(&shell.dump()).len();
    goal_stub::control(&sandbox, "ask", "");
    let started = io
        .handle()
        .block_on(j.call(&client, start_goal("E2E_GOAL_OLD_SERVER")));
    let goal: Goal =
        serde_json::from_value(started.expect("start_goal")).expect("start_goal answers a goal");
    j.alias(&goal.id, "$OLD_GOAL");
    j.alias(&goal.session_id, "$OLD_GOAL_SESSION");
    let old_unopened = posts(&mut shell, from);
    let (tab_ws, tab_key) = (own_ws.clone(), goal.session_id.clone());
    shell.nav(move |n, _, cx| n.open_tab(&tab_ws, TabSpec::keyed(SESSION, tab_key, "goal"), cx));
    let (old_asking, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(goal.session_id) && painted(d, &allow(d))
    });
    let request = text(&d, "/session/pendingPermission/requestId");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let from = notified(&shell.dump()).len();
    let allowed = io
        .handle()
        .block_on(client.respond_permission(goal.session_id.clone(), request, true, None))
        .is_ok();
    let old_opened = posts(&mut shell, from);
    goal_stub::clear(&sandbox, "ask");
    let _ = io.handle().block_on(client.stop_goal(goal.id.clone()));
    let _ = io
        .handle()
        .block_on(client.kill_session(goal.session_id.clone()));
    shell.link().hide_features(&[]);
    shell.link().replace_text(
        &json!({ "kind": "session", "sessionId": session }).to_string(),
        &json!({ "kind": "mergeQueue", "projectPath": project }).to_string(),
    );
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    j.guard(
        "the app posts it itself, once each time",
        old_unopened == [pair("Own: Goal needs an answer", "Bash permission")]
            && old_asking
            && allowed
            && old_opened == own_ask("Bash · echo hi"),
        json!({ "unopened": old_unopened, "asking": old_asking, "allowed": allowed, "opened": old_opened }),
    );
    let _ = io.handle().block_on(j.call(
        &client,
        Request::ArchiveWorkstream {
            id: own_ws.clone(),
            skip_scripts: true,
        },
    ));

    j.step("a merge queue notice posts, except over the board it is about");
    shell.set_active(true);
    let mut queue_notice = |shell: &mut Shell| {
        let from = notified(&shell.dump()).len();
        io.handle().block_on(lead_mcp.call(
            "notify_user",
            json!({ "title": "The merge queue stopped", "body": "x".repeat(300) }),
        ));
        shell.wait(Duration::from_secs(3), |_| false);
        notified_since(&shell.dump(), from)
    };
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let away = queue_notice(&mut shell);
    let board = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&board), cx));
    shell.wait(SETTLE, |d| d["shell"]["route"]["project"] == json!(project));
    let on_board = queue_notice(&mut shell);
    shell.link().clear_replace_text();
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    j.guard(
        "it posts once from elsewhere, cut to 200 characters, and not at all on the board",
        away == [("The merge queue stopped".to_string(), format!("{}…", "x".repeat(200)))]
            && on_board.is_empty(),
        json!({ "away": away.iter().map(|(t, b)| json!([t, b.chars().count()])).collect::<Vec<_>>(), "onBoard": on_board }),
    );

    j.step("when the Lead cannot relaunch, the dock shows why");
    let broken = sandbox.root.join("missing-claude-binary");
    io.handle()
        .block_on(client.set_binary_override(
            hyprlayer_core::process::binaries::BinaryKind::Claude,
            Some(broken.display().to_string()),
        ))
        .expect("set_binary_override");
    shell.nav({
        let project = project.clone();
        move |nav, window, cx| nav.open_lead(&project, window, cx)
    });
    shell.wait(SETTLE, |d| painted(d, "lead-dock-expand"));
    shell.click("lead-dock-expand");
    shell.wait(SETTLE, |d| painted(d, "lead-dock-panel-restart"));
    shell.click("lead-dock-panel-restart");
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted(d, "lead-note") && lead(d)["note"]["title"] == json!("Lead couldn't relaunch")
    });
    let reason = lead(&d)["note"]["body"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    io.handle()
        .block_on(
            client.set_binary_override(hyprlayer_core::process::binaries::BinaryKind::Claude, None),
        )
        .expect("clear_binary_override");
    j.guard(
        "the dock's note strip shows the relaunch failure reason",
        shown && !reason.is_empty(),
        json!({ "title": lead(&d)["note"]["title"], "hasBody": !reason.is_empty() }),
    );
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| phase(d) == "closed");

    j.step("a Lead that no longer runs restores from its log after a relaunch, and leaves focus in the ask bar");
    // A restart settles the idle Lead's row to idle with no harness behind it.
    let mut restarted = None;
    shell = shell.reopen_after(&io, &sandbox, |_| {
        let killed = io.handle().block_on(server.kill());
        restarted = Some((killed, io.handle().block_on(Server::start(&sandbox))));
    });
    let (killed, server) = restarted.expect("the server restarted");
    let client = server.client();
    let ended = io.handle().block_on(async {
        for _ in 0..300 {
            let active = client.list_active_sessions().await.unwrap_or_default();
            if !active.iter().any(|a| a.session.id == session) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    });
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    // Long enough for the Lead's tab to read its log in the background.
    shell.wait(Duration::from_secs(2), |_| false);
    shell.type_text("E2E_AFTER");
    let kept = lead(&shell.dump())["ask"].clone();
    shell.clear_field();
    let expanded = shell.click("lead-dock-expand");
    let (restored, d) = shell.wait(SETTLE, |d| {
        let rows = chat(d);
        phase(d) == "open"
            && rows.iter().any(|r| r.starts_with("user: E2E_LEAD"))
            && rows.iter().any(|r| r == "assistant: counter is 1")
    });
    j.guard(
        "the expanded dock shows the ended Lead's transcript, not a spinner, and typing stayed in the ask bar",
        killed && ended && kept == json!("E2E_AFTER") && expanded && restored,
        json!({
            "ended": ended,
            "ask": kept,
            "restored": restored,
            "rows": chat(&d).len(),
        }),
    );

    j.step("a click that starts the app opens its workstream once the list arrives");
    let early = Target::from_id(&format!("hyprlayer:17:ws:{ws}")).expect("main's notification id");
    shell.quit();
    let mut shell = Shell::open_as(&io, &sandbox, "started", |config| config);
    notify::click(early);
    let (landed, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws));
    j.guard(
        "the click made before the window was up lands on that workstream",
        landed,
        json!({ "landed": landed }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
