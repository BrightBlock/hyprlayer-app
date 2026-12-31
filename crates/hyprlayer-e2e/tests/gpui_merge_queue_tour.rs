use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Focusable as _, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, point, px,
};
use gpui_component::WindowExt as _;
use hyprlayer_client::hosts::HostsFile;
use hyprlayer_client::setup::{SetupStart, SetupStep};
use hyprlayer_core::models::{
    AgentControlLevel, MergeApproval, MergeEntry, MergeEntryState, MergeGroup, MergeLine,
    MergeLineState, MergePlace, MergePlaces,
};
use hyprlayer_core::pr::MergeMethod;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::features::tour::place::{MARGIN, RING_MARGIN};
use hyprlayer_desktop::features::tour::practice::{DARK_MODE_ID, EXPORT_CSV_ID, FASTER_SEARCH_ID};
use hyprlayer_desktop::features::tour::steps::TourPath;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::state::merge_line::TestMergeState;
use hyprlayer_e2e::agent_stub::{McpDriver, env_var, set_level, tool_text, wait_agent_env};
use hyprlayer_e2e::desktop::{Shell, page, painted, release_split};
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_ui::scale::BASE_REM;
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);
const LEAD_START: Duration = Duration::from_secs(120);
const PAINT: Duration = Duration::from_secs(10);

fn gh_calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn parsed_tool(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

const ALLOWED_PRACTICE_RPCS: &[&str] = &[
    "get_account",
    "get_bootstrap",
    "get_host_stats",
    "get_merge_method",
    "get_project",
    "get_project_icon_image",
    "get_project_thoughts_status",
    "get_repo_avatar",
    "get_scripts",
    "get_settings",
    "get_setup_status",
    "get_thoughts_git_status",
    "get_workstream_git_status",
    "list_active_sessions",
    "list_agent_files",
    "list_archived_workstreams",
    "list_custom_prompts",
    "list_lead_reviews",
    "list_leads",
    "list_merge_lines",
    "list_providers",
    "list_pty_agents",
    "list_skill_files",
    "list_thoughts_projects",
    "list_workstream_docs",
    "list_workstreams",
    "ping",
    "query_docs",
    "subscribe_events",
    "watch_sessions",
    "worktree_git_status",
];

const ALLOWED_PAUSED_READ_RPCS: &[&str] = &[
    "account_status",
    "default_shell_name",
    "get_lead_queue",
    "get_pr_status",
    "get_session_transcript",
    "get_setup_status",
    "get_thoughts_git_status",
    "get_workstream_diff",
    "get_workstream_git_log",
    "list_agent_files",
    "list_all_workstreams",
    "list_lead_queue",
    "list_lead_threads",
    "list_running_scripts",
    "list_skill_files",
    "list_workstream_sessions",
    "preview_merge_join",
    "query_docs",
    "workstream_pr_status",
    "worktree_root",
];

const BLOCKED_PRACTICE_CHORDS: &[&str] = &[
    "ws.commit",
    "ws.ship",
    "tab.close",
    "tab.archive",
    "tab.new",
    "tab.reopen",
    "tab.toggleSplit",
    "pane.splitDown",
    "view.toggleChangesSidebar",
    "search.open",
    "prompts.palette",
    "nav.settings",
    "view.toggleProjectSidebar",
    "view.toggleLeadPanel",
    "lead.open",
    "ws.new",
    "project.open",
    "ws.review",
    "scripts.run",
    "session.stop",
    "session.clear",
    "session.togglePlan",
    "terminal.open",
    "terminal.toggleFullscreen",
    "view.toggleArchivedAgents",
    "view.toggleMarkdownPreview",
    "nav.back",
    "nav.dashboard",
    "nav.library",
    "nav.projectDocs",
    "doc.new",
];

fn disallowed_practice_rpc(cmd: &str) -> bool {
    cmd.ends_with(":practice") || !ALLOWED_PRACTICE_RPCS.contains(&cmd)
}

fn disallowed_paused_rpc(cmd: &str) -> bool {
    cmd.ends_with(":practice")
        || (!ALLOWED_PRACTICE_RPCS.contains(&cmd) && !ALLOWED_PAUSED_READ_RPCS.contains(&cmd))
}

fn tour(d: &Value) -> &Value {
    &d["tour"]
}

fn at(d: &Value, step: &str) -> bool {
    tour(d)["active"]["step"] == json!(step)
}

fn dispatch_pointer(shell: &mut Shell, events: impl IntoIterator<Item = PlatformInput>) {
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            for event in events {
                window.dispatch_event(event, cx);
            }
        });
    shell.cx.run_until_parked();
}

fn flush_frame(shell: &mut Shell) {
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    shell.cx.run_until_parked();
}

fn drag_card_start(shell: &mut Shell, from_id: &str, to_pos: Point<Pixels>) -> Point<Pixels> {
    flush_frame(shell);
    let from = shell
        .bounds_of(&format!("card:{from_id}"))
        .expect("drag source card")
        .center();
    let mid = point((from.x + to_pos.x) * 0.5, (from.y + to_pos.y) * 0.5);
    let m = Modifiers::default();
    dispatch_pointer(
        shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers: m,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: m,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: mid,
                pressed_button: Some(MouseButton::Left),
                modifiers: m,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to_pos,
                pressed_button: Some(MouseButton::Left),
                modifiers: m,
            }),
        ],
    );
    flush_frame(shell);
    to_pos
}

fn drag_card_drop(shell: &mut Shell, to_pos: Point<Pixels>) {
    flush_frame(shell);
    dispatch_pointer(
        shell,
        [PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: to_pos,
            modifiers: Modifiers::default(),
            click_count: 1,
        })],
    );
    flush_frame(shell);
}

fn set_zoom_steps(shell: &mut Shell, steps: u8) -> u8 {
    let mut target = 0;
    shell.nav(|n, _, cx| {
        n.set_appearance(
            |a| {
                a.zoom = 0;
                for _ in 0..steps {
                    a.zoom = a.zoom_step(true);
                }
                target = a.zoom_level();
            },
            cx,
        );
    });
    shell.next_frames(3);
    target
}

fn inside_margin(b: Bounds<Pixels>, view: gpui::Size<Pixels>, margin: f32) -> bool {
    let tol = 1.5;
    let m = margin - tol;
    f32::from(b.left()) >= m
        && f32::from(b.top()) >= m
        && f32::from(b.right()) <= f32::from(view.width) - m
        && f32::from(b.bottom()) <= f32::from(view.height) - m
}

fn check_geometry(shell: &mut Shell, label: &str, expect_ring: bool) -> (bool, Value) {
    let configs = [
        (1440.0, 900.0, 0u8),
        (1180.0, 620.0, 0),
        (1440.0, 900.0, 3),
        (1180.0, 620.0, 3),
    ];
    let mut failures = Vec::new();
    for (w, h, zoom_steps) in configs {
        shell.resize(w, h);
        shell.next_frames(2);
        let expected_zoom = set_zoom_steps(shell, zoom_steps);
        let (settled, _) = shell.wait(Duration::from_secs(5), |d| {
            painted(d, "tour-coach")
                && (!expect_ring || painted(d, "tour-highlight"))
                && d["zoom"]["shown"] == json!(expected_zoom)
        });
        shell.next_frames(4);
        let (view, zoom) = shell
            .cx
            .update_window(shell.window.into(), |_, window, _| {
                (
                    window.viewport_size(),
                    f32::from(window.rem_size()) / BASE_REM,
                )
            })
            .expect("window metrics");
        let (coach, ring, also) = shell.cx.read(|cx| {
            (
                Tracker::find(cx, "tour-coach"),
                Tracker::find(cx, "tour-highlight"),
                Tracker::find(cx, "tour-also-highlight"),
            )
        });
        let coach_ok = coach.is_some_and(|c| inside_margin(c, view, MARGIN * zoom));
        let ring_ok =
            !expect_ring || ring.is_some_and(|r| inside_margin(r, view, RING_MARGIN * zoom));
        let also_ok = also.is_none_or(|a| inside_margin(a, view, RING_MARGIN * zoom));
        let clear = match (coach, ring) {
            (Some(c), Some(r)) => {
                let ix = c.intersect(&r);
                f32::from(ix.size.width) <= 1.0 || f32::from(ix.size.height) <= 1.0
            }
            _ => true,
        };
        if !(settled && coach_ok && ring_ok && also_ok && clear) {
            failures.push(json!({
                "step": label,
                "size": [w, h],
                "zoomSteps": zoom_steps,
                "zoomShown": expected_zoom,
                "settled": settled,
                "coachOk": coach_ok,
                "ringOk": ring_ok,
                "alsoOk": also_ok,
                "clear": clear,
                "coach": coach.map(|b| [f32::from(b.left()), f32::from(b.top()), f32::from(b.right()), f32::from(b.bottom())]),
                "ring": ring.map(|b| [f32::from(b.left()), f32::from(b.top()), f32::from(b.right()), f32::from(b.bottom())]),
                "view": [f32::from(view.width), f32::from(view.height)],
            }));
        }
    }
    shell.resize(1440.0, 900.0);
    shell.next_frames(2);
    let _ = set_zoom_steps(shell, 0);
    shell.next_frames(3);
    (failures.is_empty(), json!(failures))
}

fn passing_ci() -> Vec<Value> {
    vec![json!({
        "__typename": "CheckRun",
        "name": "ci",
        "status": "COMPLETED",
        "conclusion": "SUCCESS",
        "startedAt": "2026-01-01T00:00:00Z",
        "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": "ci" } } },
    })]
}

#[test]
fn gpui_merge_queue_tour() {
    #[cfg(feature = "render-capture")]
    if std::env::var_os("HYPRLAYER_CAPTURE_TOUR").is_some() {
        capture::run();
        return;
    }

    let io = Io::start();
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
    let _bare = fake_gh::github(&mut sandbox, &gh_state, &repo);

    sandbox.git(&repo, &["checkout", "--quiet", "-B", "cart-totals", "main"]);
    std::fs::write(repo.join("cart.txt"), "cart\n").expect("write branch file");
    sandbox.git(&repo, &["add", "cart.txt"]);
    sandbox.git(&repo, &["commit", "--quiet", "-m", "Cart totals"]);
    sandbox.git(
        &repo,
        &["push", "--quiet", "--force", "origin", "cart-totals"],
    );
    sandbox.git(&repo, &["checkout", "--quiet", "main"]);
    open_pr(
        &gh_state,
        "cart-totals",
        FakePr {
            base: "main",
            merge_state: "CLEAN",
            review_decision: "APPROVED",
            checks: passing_ci(),
            ..FakePr::new(412, "OPEN")
        },
    );

    let mut j = Journey::new("gpui_merge_queue_tour", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some("cargo test".to_string()),
                ..Default::default()
            },
        ))
        .expect("set project check script");
    let real_ws = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Cart totals rounding",
    ));
    let real_ws_id = text(&real_ws, "/item/id");
    j.alias(&real_ws_id, "$REAL_WS");
    let _ = io
        .handle()
        .block_on(client.attach_workstream_pr(real_ws_id.clone(), 412));

    let notes_release = release_split(
        "0.11.0",
        "Pull requests line up in a merge queue, get tested together and merge in order.",
        &[
            "Finished work is tested together, then merged in order",
            "Drag a card on the board to queue it or move it",
            "Drag projects in the rail to reorder them",
        ],
        &[],
    );
    let mut shell = Shell::open_fresh_on(&io, &sandbox, notes_release);
    shell.resize(1440.0, 900.0);
    let tile = format!("projects:{project}");
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && tour(d)["decided"] == json!(true)
            && painted(d, &tile)
    });
    shell.click(&tile);
    let (on_board, _) = shell.wait(SETTLE, |d| {
        page(d) == "board" && painted(d, &format!("card:{real_ws_id}"))
    });
    let _ = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["board"]["mergeLine"]["enabled"] == json!(true)
    });

    j.step("Narrow workstream with running session and mergeable PR: practice locks down shortcuts, buttons, drawers, focus, sidebar navigation, server switch, and live queue events");
    let (ws_session_obj, _, ws_stream, _ws_events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            real_ws_id.clone(),
            Stage::Implement,
            String::new(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start running session on workstream");
    let ws_session = ws_session_obj.id;
    j.alias(&ws_session, "$WS_SESSION");
    goal_stub::control_for(&sandbox, &ws_session, "hold", "");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: ws_session.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(ws_stream));
    let _ = io.handle().block_on(client.send_user_message(
        ws_session.clone(),
        "E2E_HOLD".into(),
        Vec::new(),
        None,
        None,
        None,
    ));
    shell.click(&format!("workstreams:{real_ws_id}"));
    shell.wait(SETTLE, |d| page(d) == "workstream");
    shell.nav({
        let ws = real_ws_id.clone();
        let sess = ws_session.clone();
        move |n, _, cx| n.select_agent_tab(&ws, &sess, "Agent", cx)
    });
    let (on_ws, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["session"]["id"] == json!(ws_session)
            && d["lists"]["sessions"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["key"] == json!(ws_session)))
    });
    shell.nav(|n, window, cx| {
        if let Some(view) = n.active_view()
            && let Some(tab) = SessionTab::of(&view)
            && let Some(c) = tab.read(cx).composer(cx)
        {
            c.update(cx, |c, cx| c.focus(window, cx));
        }
    });
    shell.next_frames(2);
    let composer_handle = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.focused(cx))
        .ok()
        .flatten();
    shell.resize(1180.0, 620.0);
    shell.next_frames(2);
    let (narrow_ws_ready, _) = shell.wait(PAINT, |d| painted(d, "titlebar-changes"));
    let gh_before_narrow = gh_calls(&gh_state);
    let _ = shell.link().take_commands();

    shell.click("quick-settings");
    shell.wait(PAINT, |d| painted(d, "quick-settings:link:tour"));
    shell.click("quick-settings:link:tour");
    shell.wait(PAINT, |d| painted(d, "quick-settings:tour:merge-queue"));
    shell.click("quick-settings:tour:merge-queue");
    let (narrow_step1, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.intro") && painted(d, "tour-coach") && painted(d, "practice-leave")
    });
    shell.click("tour-next");
    let _ = set_zoom_steps(&mut shell, 2);
    let (narrow_step2, d_narrow2) = shell.wait(SETTLE, |d| {
        at(d, "mq.add") && painted(d, "tour-highlight") && painted(d, "practice-leave")
    });
    let _ = shell.link().take_commands();

    let titlebar_locked = !painted(&d_narrow2, "titlebar-changes")
        && !painted(&d_narrow2, "titlebar-panel")
        && !painted(&d_narrow2, "open-in")
        && !painted(&d_narrow2, "quick-settings")
        && !painted(&d_narrow2, "account-button")
        && !painted(&d_narrow2, "lead-reviews")
        && !painted(&d_narrow2, "drawer:diff")
        && !painted(&d_narrow2, "drawer:project")
        && !painted(&d_narrow2, "status-branch")
        && !painted(&d_narrow2, "scripts-button");

    let mut shortcut_leaks = Vec::new();
    for chord_id in BLOCKED_PRACTICE_CHORDS {
        let _ = shell.chord(chord_id);
        shell.next_frames(2);
        let d_now = shell.dump();
        let leaked = !at(&d_now, "mq.add")
            || tour(&d_now)["practice"] != json!(true)
            || !d_now["shell"]["overlay"].is_null()
            || !d_now["shell"]["drawer"].is_null()
            || !d_now["shell"]["createWorkstream"].is_null()
            || !d_now["shell"]["addProject"].is_null()
            || d_now["shell"]["quickSettings"]["open"] == json!(true)
            || !d_now["shell"]["review"].is_null();
        if leaked {
            shortcut_leaks.push((*chord_id).to_string());
        }
    }
    let narrow_step_2_pre = shell.dump();
    if painted(&narrow_step_2_pre, &format!("projects-new:{project}")) {
        shell.click(&format!("projects-new:{project}"));
    }
    if painted(&narrow_step_2_pre, "projects-menu") {
        shell.click("projects-menu");
    }
    shell.click("projects-add");
    shell.right_click(&format!("workstreams:{real_ws_id}"));
    shell.next_frames(2);
    let d_after_sidebar_clicks = shell.dump();
    let no_ws_menu = !painted(&d_after_sidebar_clicks, "menu:archive")
        && !painted(&d_after_sidebar_clicks, "menu:rename")
        && !painted(&d_after_sidebar_clicks, &format!("projects-new:{project}"))
        && !painted(&d_after_sidebar_clicks, "projects-menu")
        && d_after_sidebar_clicks["shell"]["createWorkstream"].is_null()
        && d_after_sidebar_clicks["shell"]["addProject"].is_null();

    let zoom_before_key = shell.dump()["zoom"]["level"].as_u64();
    let _ = shell.chord("view.zoomOut");
    shell.next_frames(2);
    let zoom_after_out = shell.dump()["zoom"]["level"].as_u64();
    let _ = shell.chord("view.zoomIn");
    shell.next_frames(2);
    let zoom_allowed = zoom_before_key.is_some() && zoom_after_out != zoom_before_key;

    let narrow_practice_rpcs = shell.link().take_commands();
    let bad_narrow_rpcs: Vec<String> = narrow_practice_rpcs
        .iter()
        .filter(|c| disallowed_practice_rpc(c))
        .cloned()
        .collect();

    shell.key("escape");
    let (esc_from_chat_paused, d_after_esc) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("paused")
            && tour(d)["practice"] == json!(false)
            && page(d) == "workstream"
    });
    let focus_restored = composer_handle.is_some()
        && shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| window.focused(cx))
            .ok()
            .flatten()
            == composer_handle;
    let session_still_running = d_after_esc["session"]["id"] == json!(ws_session)
        && d_after_esc["lists"]["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["key"] == json!(ws_session)));

    let _ = set_zoom_steps(&mut shell, 0);
    shell.next_frames(2);
    shell.click("tour-resume");
    shell.wait(PAINT, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    shell.wait(SETTLE, |d| {
        at(d, "mq.add") && tour(d)["practice"] == json!(true)
    });
    shell.click(&format!("projects-lead:{project}"));
    let (sidebar_left_practice, _) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("paused")
            && tour(d)["practice"] == json!(false)
            && page(d) == "board"
    });

    shell.next_frames(2);
    shell.nav(|n, _, cx| {
        n.board.read(cx).set_scroll_offsets(-120.0, 0.0);
    });
    shell.next_frames(2);
    let real_scroll_before = shell.nav(|n, _, cx| n.board.read(cx).scroll_offsets());

    shell.click("tour-resume");
    shell.wait(PAINT, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    shell.wait(SETTLE, |d| {
        at(d, "mq.add") && tour(d)["practice"] == json!(true)
    });
    shell.nav(|n, _, cx| {
        n.hosts.update(cx, |h, cx| {
            let file = HostsFile {
                active: Some("other-host".to_string()),
                ..Default::default()
            };
            h.request_switch(file, cx);
        });
    });
    let (switch_left_practice, _) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("paused")
            && tour(d)["practice"] == json!(false)
            && d["hosts"]["model"]["confirm"]["kind"] == json!("switch")
    });
    shell.nav(|n, _, cx| {
        n.hosts.update(cx, |h, cx| {
            h.confirm = None;
            cx.notify();
        });
    });
    shell.next_frames(2);

    let gh_after_narrow = gh_calls(&gh_state);
    shell.click("tour-resume");
    shell.wait(PAINT, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    shell.wait(SETTLE, |d| {
        at(d, "mq.add") && tour(d)["practice"] == json!(true)
    });
    let practice_before_event = shell.dump()["shell"]["board"]["mergeLine"]["inLine"].clone();
    let _ =
        io.handle()
            .block_on(client.join_merge_line(real_ws_id.clone(), MergePlace::Back, None));
    shell.next_frames(4);
    let practice_after_event = shell.dump()["shell"]["board"]["mergeLine"]["inLine"].clone();
    let practice_unaffected_by_event =
        practice_before_event == practice_after_event && at(&shell.dump(), "mq.add");
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(real_ws_id.clone()));
    shell.click("practice-leave");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    shell.next_frames(2);
    let real_scroll_after = shell.nav(|n, _, cx| n.board.read(cx).scroll_offsets());
    let scroll_restored =
        real_scroll_before.0 < -10.0 && (real_scroll_after.0 - real_scroll_before.0).abs() <= 2.0;
    shell.click("tour-resume");
    shell.wait(PAINT, |d| painted(d, "tour-resume-end"));
    shell.click("tour-resume-end");
    shell.wait(SETTLE, |d| tour(d)["paused"].is_null());

    let _ = io
        .handle()
        .block_on(client.kill_session(ws_session.clone()));
    shell.resize(1440.0, 900.0);
    let _ = set_zoom_steps(&mut shell, 0);
    shell.click(&format!("projects-lead:{project}"));
    shell.wait(SETTLE, |d| {
        page(d) == "board" && painted(d, &format!("card:{real_ws_id}"))
    });
    j.guard(
        "narrow workstream with running session locks down all shortcuts/chrome during practice, Escape works without manual focus and restores focus, sidebar/server switch pauses cleanly, real board scroll is restored, and real queue events do not disturb practice",
        on_ws
            && narrow_ws_ready
            && narrow_step1
            && narrow_step2
            && titlebar_locked
            && shortcut_leaks.is_empty()
            && no_ws_menu
            && zoom_allowed
            && bad_narrow_rpcs.is_empty()
            && esc_from_chat_paused
            && focus_restored
            && session_still_running
            && sidebar_left_practice
            && switch_left_practice
            && scroll_restored
            && practice_unaffected_by_event
            && gh_after_narrow == gh_before_narrow,
        json!({
            "titlebarLocked": titlebar_locked,
            "shortcutLeaks": shortcut_leaks,
            "noWsMenu": no_ws_menu,
            "zoomAllowed": zoom_allowed,
            "badNarrowRpcs": bad_narrow_rpcs,
            "escFromChatPaused": esc_from_chat_paused,
            "focusRestored": focus_restored,
            "sessionStillRunning": session_still_running,
            "sidebarLeftPractice": sidebar_left_practice,
            "switchLeftPractice": switch_left_practice,
            "scrollRestored": scroll_restored,
            "scrollBefore": real_scroll_before,
            "scrollAfter": real_scroll_after,
            "practiceUnaffectedByEvent": practice_unaffected_by_event,
        }),
    );

    let gh_before = gh_calls(&gh_state);
    let _ = shell.link().take_commands();
    let mut practice_rpcs: Vec<String> = Vec::new();
    let mut paused_rpcs: Vec<String> = Vec::new();
    let mut collect_practice_rpcs = |shell: &Shell| {
        practice_rpcs.extend(shell.link().take_commands());
    };
    let mut collect_paused_rpcs = |shell: &Shell| {
        paused_rpcs.extend(shell.link().take_commands());
    };

    j.step(
        "Quick settings Take the tour opens picker A and starts Merge queue on the practice board",
    );
    shell.click("quick-settings");
    let (qs_open, d) = shell.wait(PAINT, |d| {
        painted(d, "quick-settings:link:tour") && d["shell"]["quickSettings"]["open"] == json!(true)
    });
    let tour_meta = d["shell"]["quickSettings"]["links"]
        .as_array()
        .and_then(|l| l.iter().find(|r| r["to"] == json!("tour")))
        .and_then(|r| r["meta"].as_str())
        .map(str::to_string);
    shell.click("quick-settings:link:tour");
    let (picker_open, _) = shell.wait(PAINT, |d| {
        painted(d, "quick-settings:tour:lead-engineer")
            && painted(d, "quick-settings:tour:merge-queue")
    });
    shell.click("quick-settings:tour:merge-queue");
    let (step1, d) = shell.wait(SETTLE, |d| {
        at(d, "mq.intro") && painted(d, "tour-coach") && painted(d, "practice-leave")
    });
    let (geom1_ok, geom1_err) = check_geometry(&mut shell, "mq.intro", false);
    shell.click(&format!("card:{FASTER_SEARCH_ID}"));
    shell.next_frames(3);
    let d_after_click = shell.dump();
    j.guard(
        "picker A opens with two tours, step 1 shows the practice board with chrome hidden and cards unclickable",
        ready
            && on_board
            && qs_open
            && tour_meta.as_deref() == Some("2 tours")
            && picker_open
            && step1
            && tour(&d)["practice"] == json!(true)
            && !painted(&d, "lead-dock")
            && !painted(&d, "board-new")
            && !painted(&d, "board-view-board")
            && !painted(&d, "board-view-triage")
            && !painted(&d, "board-view-table")
            && tour(&d_after_click)["practice"] == json!(true)
            && geom1_ok,
        json!({ "tourMeta": tour_meta, "geom1": geom1_err }),
    );

    j.step(
        "Step 2: Escape during drag cancels the drag first, then dragging Export to CSV adds it",
    );
    shell.click("tour-next");
    let (step2, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.add")
            && painted(d, "tour-highlight")
            && tour(d)["active"]["tryIt"] == json!("waiting")
    });
    let (geom2_ok, geom2_err) = check_geometry(&mut shell, "mq.add", true);
    let fix_bounds = shell
        .bounds_of(&format!(
            "card:{}",
            hyprlayer_desktop::features::tour::practice::FIX_LOGIN_ID
        ))
        .expect("fix login bounds");
    let join_target = point(fix_bounds.center().x, fix_bounds.bottom() - px(4.0));
    drag_card_start(&mut shell, EXPORT_CSV_ID, join_target);
    let (dragging, _) = shell.wait(PAINT, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"] == json!(EXPORT_CSV_ID)
            && painted(d, "merge-drag-lifted")
    });
    shell.key("escape");
    let (drag_cancelled, d_cancel) = shell.wait(PAINT, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"].is_null()
    });
    let still_in_tour = at(&d_cancel, "mq.add") && painted(&d_cancel, "tour-coach");
    let to_pos = drag_card_start(&mut shell, EXPORT_CSV_ID, join_target);
    let (gap_shown, _) = shell.wait(PAINT, |d| painted(d, "merge-drag-gap"));
    drag_card_drop(&mut shell, to_pos);
    let (added, d_added) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "first Escape cancels the drag without leaving the tour, and dropping adds Export to CSV",
        step2
            && geom2_ok
            && dragging
            && drag_cancelled
            && still_in_tour
            && gap_shown
            && added
            && tour(&d_added)["view"]["canAdvance"] == json!(true),
        json!({ "geom2": geom2_err, "dragging": dragging, "dragCancelled": drag_cancelled, "stillInTour": still_in_tour, "added": added }),
    );

    j.step("Step 3: menu omits PR/plan items, leaving halfway and relaunching keep step 3, dragging to #1 completes it");
    shell.click("tour-next");
    let (step3, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.order")
            && painted(d, "tour-highlight")
            && tour(d)["active"]["tryIt"] == json!("waiting")
    });
    let (geom3_ok, geom3_err) = check_geometry(&mut shell, "mq.order", true);
    shell.right_click(&format!("card:{EXPORT_CSV_ID}"));
    let (menu_shown, d_menu) = shell.wait(PAINT, |d| painted(d, "menu:merge-next"));
    let menu_clean = menu_shown
        && painted(&d_menu, "menu:merge-take-out")
        && !painted(&d_menu, "menu:pr-open")
        && !painted(&d_menu, "menu:pr-attach")
        && !painted(&d_menu, "menu:pr-detach")
        && !painted(&d_menu, "menu:run-until-met");
    shell.key("escape");
    let (menu_closed, d_after_menu) = shell.wait(PAINT, |d| !painted(d, "menu:merge-next"));
    let still_step3 = at(&d_after_menu, "mq.order");
    collect_practice_rpcs(&shell);
    shell.key("escape");
    let (paused, d_paused) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("paused")
            && painted(d, "tour-resume")
            && painted(d, &format!("card:{real_ws_id}"))
    });
    shell.click("quick-settings");
    shell.wait(PAINT, |d| painted(d, "quick-settings:link:tour"));
    shell.click("quick-settings:link:tour");
    let (picker_resume, _) = shell.wait(PAINT, |d| {
        painted(d, "quick-settings:tour:merge-queue")
            && d["shell"]["quickSettings"]["toursOpen"] == json!(true)
    });
    shell.key("escape");
    shell.wait(PAINT, |d| {
        d["shell"]["quickSettings"]["open"] == json!(false)
    });
    shell.click("tour-resume");
    let (resume_menu, _) = shell.wait(PAINT, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    let (resumed, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.order") && painted(d, "practice-leave")
    });

    collect_paused_rpcs(&shell);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.resize(1440.0, 900.0);
    let (reopened_real, d_reopen) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && tour(d)["decided"] == json!(true)
            && tour(d)["practice"] == json!(false)
            && painted(d, "tour-resume")
            && painted(d, &tile)
    });
    let _ = shell.link().take_commands();
    shell.click(&tile);
    let (reopened_board, _) = shell.wait(SETTLE, |d| {
        page(d) == "board" && painted(d, &format!("card:{real_ws_id}"))
    });
    let _ = shell.link().take_commands();
    shell.click("quick-settings");
    shell.wait(PAINT, |d| painted(d, "quick-settings:link:tour"));
    shell.click("quick-settings:link:tour");
    shell.wait(PAINT, |d| painted(d, "quick-settings:tour:merge-queue"));
    shell.click("quick-settings:tour:merge-queue");
    let (resumed_after_reopen, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.order")
            && d["shell"]["quickSettings"]["open"] == json!(false)
            && painted(d, "tour-highlight")
            && painted(d, "practice-leave")
            && painted(d, &format!("card:{FASTER_SEARCH_ID}"))
            && painted(d, &format!("card:{EXPORT_CSV_ID}"))
            && painted(d, &format!("merge-number:{EXPORT_CSV_ID}:4"))
    });
    shell.next_frames(2);
    collect_paused_rpcs(&shell);

    let top_bounds = shell
        .bounds_of(&format!("card:{FASTER_SEARCH_ID}"))
        .expect("faster search bounds");
    let to_top = drag_card_start(
        &mut shell,
        EXPORT_CSV_ID,
        point(top_bounds.center().x, top_bounds.top() + px(8.0)),
    );
    shell.wait(PAINT, |d| painted(d, "merge-drag-gap"));
    drag_card_drop(&mut shell, to_top);
    let (ordered, d_ordered) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "context menu is clean, pausing and reopening restore the real board and resume at step 3, and moving to #1 completes it",
        step3
            && geom3_ok
            && menu_clean
            && menu_closed
            && still_step3
            && paused
            && tour(&d_paused)["practice"] == json!(false)
            && picker_resume
            && resume_menu
            && resumed
            && reopened_real
            && reopened_board
            && tour(&d_reopen)["paused"]["step"] == json!("mq.order")
            && resumed_after_reopen
            && ordered
            && tour(&d_ordered)["view"]["canAdvance"] == json!(true),
        json!({ "geom3": geom3_err, "menuClean": menu_clean, "paused": paused, "reopenedReal": reopened_real, "ordered": ordered }),
    );

    j.step("Step 4: batch checks, Faster search fails and opens its sample output popover");
    shell.click("tour-next");
    let (step4_wait, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.check")
            && painted(d, "tour-highlight")
            && tour(d)["active"]["tryIt"] == json!("waiting")
    });
    shell.advance_clock(Duration::from_millis(2000));
    let (step4_done, _) = shell.wait(SETTLE, |d| {
        tour(d)["active"]["tryIt"] == json!("done")
            && painted(d, &format!("card-merge-detail:{FASTER_SEARCH_ID}"))
    });
    shell.click(&format!("card-merge-detail:{FASTER_SEARCH_ID}"));
    let (detail_open, d_detail) = shell.wait(PAINT, |d| painted(d, "merge-detail"));
    let detail_text = d_detail["shell"]["board"]["mergeLine"]["detailPopover"]["body"]["text"]
        .as_str()
        .unwrap_or_default()
        .contains("retries_twice_then_gives_up");
    shell.key("escape");
    let (detail_closed, d_after_detail) = shell.wait(PAINT, |d| !painted(d, "merge-detail"));
    let (geom4_ok, geom4_err) = check_geometry(&mut shell, "mq.check", true);
    j.guard(
        "Faster search fails on timer, Check failed opens sample output, Escape closes only the popover",
        step4_wait
            && step4_done
            && detail_open
            && detail_text
            && detail_closed
            && at(&d_after_detail, "mq.check")
            && geom4_ok,
        json!({ "geom4": geom4_err, "detailOpen": detail_open, "detailText": detail_text }),
    );

    j.step("Step 5: taking both cards out lets Take me there restore them, then Merge both moves both cards to Merged and shifts the ring");
    shell.click("tour-next");
    let (step5_wait, _) = shell.wait(SETTLE, |d| {
        at(d, "mq.ok")
            && tour(d)["active"]["target"] == json!("queue-cards:waiting")
            && painted(d, &format!("card-merge-ok:{EXPORT_CSV_ID}"))
            && painted(d, "tour-highlight")
    });
    let (geom5a_ok, geom5a_err) = check_geometry(&mut shell, "mq.ok:waiting", true);
    shell.right_click(&format!("card:{EXPORT_CSV_ID}"));
    shell.wait(PAINT, |d| painted(d, "menu:merge-take-out"));
    shell.click("menu:merge-take-out");
    shell.wait(PAINT, |d| {
        !painted(d, &format!("card-merge-ok:{EXPORT_CSV_ID}"))
    });
    shell.right_click(&format!("card:{DARK_MODE_ID}"));
    shell.wait(PAINT, |d| painted(d, "menu:merge-take-out"));
    shell.click("menu:merge-take-out");
    let (step5_missing, _) = shell.wait(SETTLE, |d| {
        painted(d, "tour-fix") && tour(d)["view"]["fix"] == json!("Take me there")
    });
    shell.click("tour-fix");
    let (step5_restored, _) = shell.wait(SETTLE, |d| {
        painted(d, &format!("card-merge-ok:{EXPORT_CSV_ID}"))
            && painted(d, "tour-highlight")
            && tour(d)["active"]["target"] == json!("queue-cards:waiting")
    });
    shell.click(&format!("card-merge-ok:{EXPORT_CSV_ID}"));
    let (step5_done, _) = shell.wait(SETTLE, |d| {
        tour(d)["active"]["tryIt"] == json!("done")
            && tour(d)["active"]["target"] == json!("queue-cards:merged")
            && painted(d, "tour-highlight")
    });
    let (geom5b_ok, geom5b_err) = check_geometry(&mut shell, "mq.ok:merged", true);
    collect_practice_rpcs(&shell);
    j.guard(
        "taking both cards out shows Take me there and restores them, and clicking Merge both merges both cards locally and moves the highlight to Merged",
        step5_wait && geom5a_ok && step5_missing && step5_restored && step5_done && geom5b_ok,
        json!({ "geom5a": geom5a_err, "step5Missing": step5_missing, "step5Restored": step5_restored, "geom5b": geom5b_err }),
    );

    j.step("Step 6: real Check setting shows read-only under the tour (Tab and right-click cannot focus or edit), Finish ends cleanly");
    shell.click("tour-next");
    let (step6, d_step6) = shell.wait(SETTLE, |d| {
        at(d, "mq.settings")
            && painted(d, "psettings-check-section")
            && painted(d, "tour-highlight")
            && painted(d, "tour-also-highlight")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!("cargo test")
    });
    let (geom6_ok, geom6_err) = check_geometry(&mut shell, "mq.settings", true);
    let dialog_focus = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.focused(cx))
        .ok()
        .flatten();
    shell.key("tab");
    shell.key("tab");
    let focus_after_tab = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.focused(cx))
        .ok()
        .flatten();
    shell.type_text("echo tab_hack");
    shell.right_click("psettings-script:check");
    let focus_after_rclick = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.focused(cx))
        .ok()
        .flatten();
    shell.type_text("echo rclick_hack");
    shell.click("psettings-script:check");
    shell.type_text("echo click_hack");
    shell.next_frames(3);
    let d_step6_after = shell.dump();
    let fields_unchanged = d_step6_after["shell"]["projectSettings"]["scripts"]["shown"]
        == json!({ "setup": "", "run": "", "archive": "", "check": "cargo test" });
    let fields_never_focused =
        focus_after_tab == dialog_focus && focus_after_rclick == dialog_focus;
    shell.click("tour-next");
    let (finished, d_fin) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("done")
            && d["shell"]["projectSettings"].is_null()
            && painted(d, &format!("card:{real_ws_id}"))
    });
    collect_paused_rpcs(&shell);
    j.guard(
        "Step 6 shows real Check disabled for focus/mouse/keyboard with both rings inside the window, and Finish restores the real board",
        step6
            && tour(&d_step6)["practice"] == json!(false)
            && geom6_ok
            && fields_unchanged
            && fields_never_focused
            && finished
            && tour(&d_fin)["active"].is_null(),
        json!({
            "geom6": geom6_err,
            "fieldsUnchanged": fields_unchanged,
            "fieldsNeverFocused": fields_never_focused,
            "shown": d_step6_after["shell"]["projectSettings"]["scripts"]["shown"],
            "finished": finished,
        }),
    );

    j.step("Only allowlisted read RPCs reached the server and fake GitHub log did not grow");
    let gh_after = gh_calls(&gh_state);
    let merges_after = fake_gh::merges(&gh_state);
    let scripts_after = io
        .handle()
        .block_on(client.get_scripts(project.clone()))
        .expect("get_scripts after tour");
    let lines_after = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list_merge_lines after tour");
    let mut bad_rpcs: Vec<String> = practice_rpcs
        .iter()
        .filter(|cmd| disallowed_practice_rpc(cmd))
        .cloned()
        .collect();
    bad_rpcs.extend(
        paused_rpcs
            .iter()
            .filter(|cmd| disallowed_paused_rpc(cmd))
            .cloned(),
    );
    j.guard(
        "zero disallowed or practice RPCs hit the server, fake gh log is unchanged, real settings and queue are untouched",
        bad_rpcs.is_empty()
            && gh_after == gh_before
            && merges_after.is_empty()
            && scripts_after.check.as_deref() == Some("cargo test")
            && lines_after.is_empty(),
        json!({
            "badRpcs": bad_rpcs,
            "ghGrowth": gh_after.len().saturating_sub(gh_before.len()),
            "ghUnchanged": gh_after == gh_before,
            "checkAfter": scripts_after.check,
            "linesAfter": lines_after.len(),
        }),
    );

    j.step("Lead Engineer tour steps all keep their ring and card inside the window at 1180x620 and zoom +3");
    shell.click("quick-settings");
    shell.wait(PAINT, |d| painted(d, "quick-settings:link:tour"));
    shell.click("quick-settings:link:tour");
    shell.wait(PAINT, |d| painted(d, "quick-settings:tour:lead-engineer"));
    shell.click("quick-settings:tour:lead-engineer");
    shell.wait(SETTLE, |d| at(d, "fr.intro") && painted(d, "tour-coach"));
    let mut lead_failures = Vec::new();
    let mut check_lead_step = |shell: &mut Shell, step_id: &str, expect_ring: bool| {
        let (on_step, _) = shell.wait(SETTLE, |d| {
            at(d, step_id)
                && painted(d, "tour-coach")
                && (!expect_ring || painted(d, "tour-highlight"))
        });
        let (ok, err) = check_geometry(shell, step_id, expect_ring);
        if !(on_step && ok) {
            lead_failures.push(json!({ "step": step_id, "onStep": on_step, "errors": err }));
        }
    };
    check_lead_step(&mut shell, "fr.intro", false);
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.how", false);
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.open", true);
    shell.click("tour-try-skip");
    check_lead_step(&mut shell, "fr.prompt", true);
    shell.resize(1180.0, 620.0);
    shell.next_frames(3);
    let (skip_in_view, skip_rect, coach_rect) = {
        let coach = shell.bounds_of("tour-coach");
        let skip = shell.bounds_of("tour-try-skip");
        let ok = coach.zip(skip).is_some_and(|(c, s)| {
            f32::from(s.top()) >= f32::from(c.top())
                && f32::from(s.bottom()) <= f32::from(c.bottom()) - 1.0
        });
        (ok, skip, coach)
    };
    shell.resize(1440.0, 900.0);
    shell.next_frames(2);
    let skip_pin_failure = (!skip_in_view).then(|| {
        json!({
            "step": "fr.prompt:skip-pinned",
            "skip": skip_rect.map(|b| [f32::from(b.top()), f32::from(b.bottom())]),
            "coach": coach_rect.map(|b| [f32::from(b.top()), f32::from(b.bottom())]),
        })
    });
    shell.click("tour-use-prompt");
    shell.key("enter");
    shell.wait(LEAD_START, |d| {
        d["shell"]["lead"]["ask"] == json!("") && tour(d)["active"]["tryIt"] == json!("done")
    });
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.expand", true);
    shell.click("lead-dock-expand");
    shell.wait(SETTLE, |d| {
        tour(d)["active"]["tryIt"] == json!("done") && d["shell"]["lead"]["dock"] == json!("open")
    });
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.handoff", true);
    let (_, d_lead) = shell.wait(SETTLE, |d| d["shell"]["lead"]["session"].is_string());
    let lead_session = text(&d_lead, "/shell/lead/session");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let env = io
        .handle()
        .block_on(wait_agent_env(&sandbox, &lead_session, SETTLE));
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&env, false);
        mcp.initialize("2025-06-18").await;
        mcp
    });
    let task_ws = text(
        &parsed_tool(
            &io.handle()
                .block_on(mcp.call("create_workstream", json!({ "title": "Tour check task" }))),
        ),
        "/id",
    );
    j.alias(&task_ws, "$TASK_WS");
    shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    let task_agent = text(
        &parsed_tool(&io.handle().block_on(mcp.call(
            "spawn_agent",
            json!({ "prompt": "Tour check task", "workstream_id": task_ws }),
        ))),
        "/sessionId",
    );
    j.alias(&task_agent, "$TASK_AGENT");
    shell.wait(SETTLE, |d| {
        d["lists"]["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["key"] == json!(task_agent)))
    });
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.agent", true);
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.stats", true);
    shell.click("tour-next");
    check_lead_step(&mut shell, "fr.report", true);
    io.handle()
        .block_on(j.call(
            &client,
            Request::ArchiveWorkstream {
                id: task_ws,
                skip_scripts: false,
            },
        ))
        .expect("archive task workstream");
    shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| tour(d)["firstRun"]["status"] == json!("done"));
    if let Some(err) = skip_pin_failure {
        lead_failures.push(err);
    }
    j.guard(
        "all 9 Lead Engineer steps stay inside the window without overlap at both sizes and zoom levels, and step 4 pins Skip this step at 1180x620",
        lead_failures.is_empty(),
        json!({ "failures": lead_failures }),
    );

    j.step(
        "Real board without the tour aligns Lead question card with NeedsOk queue card in Waiting",
    );
    if painted(&shell.dump(), "lead-dock-minimize") {
        shell.click("lead-dock-minimize");
    }
    goal_stub::control(&sandbox, "ask-question", "");
    shell.click(&format!("projects-lead:{project}"));
    shell.wait(SETTLE, |d| {
        painted(d, "lead-dock") || painted(d, "lead-dock-panel")
    });
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_ASK");
    shell.key("enter");
    shell.wait(SETTLE, |d| d["shell"]["lead"]["dock"] == json!("open"));
    shell.click("lead-dock-minimize");
    let (lead_card_shown, _) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("closed") && painted(d, "lead-card")
    });
    goal_stub::clear(&sandbox, "ask-question");
    let needs_ok_line = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: vec![MergeGroup {
            id: "g-align".to_string(),
            workstream_ids: vec![real_ws_id.clone()],
            needs_ok: Some(MergeApproval("tok-align".to_string())),
        }],
        in_line: vec![MergeEntry {
            workstream_id: real_ws_id.clone(),
            title: "Cart totals rounding".to_string(),
            pr_number: 412,
            pr_url: String::new(),
            method: MergeMethod::Squash,
            state: MergeEntryState::NeedsOk {
                since: 1_700_000_000_000.0,
            },
            group_id: Some("g-align".to_string()),
            stacked_on: None,
            places: MergePlaces::default(),
            agent_fixing_since: None,
            github_checks_pending: false,
            last_failure: None,
        }],
        out: Vec::new(),
    };
    shell.nav({
        let project = project.clone();
        move |n, _, cx| {
            let mut lines = HashMap::new();
            lines.insert(project, vec![needs_ok_line]);
            n.services.merge_lines.update(cx, |ml, cx| {
                ml.set_test_state(
                    Some(TestMergeState {
                        enabled: true,
                        lines,
                        methods: HashMap::new(),
                        previews: HashMap::new(),
                        refuse_next: None,
                        actions: Vec::new(),
                    }),
                    cx,
                );
            });
        }
    });
    let (both_waiting, _) = shell.wait(SETTLE, |d| {
        painted(d, "lead-card") && painted(d, &format!("card-merge-ok:{real_ws_id}"))
    });
    let lead_x = shell.bounds_of("lead-card").map(|b| f32::from(b.left()));
    let queue_x = shell
        .bounds_of(&format!("card:{real_ws_id}"))
        .map(|b| f32::from(b.left()));
    let aligned = lead_x
        .zip(queue_x)
        .is_some_and(|(lx, qx)| (lx - qx).abs() <= 0.5);
    shell.nav(|n, _, cx| {
        n.services
            .merge_lines
            .update(cx, |ml, cx| ml.set_test_state(None, cx));
    });
    j.guard(
        "Lead card aligns pixel-for-pixel with NeedsOk queue card in Waiting without the tour",
        lead_card_shown && both_waiting && aligned,
        json!({ "leadX": lead_x, "queueX": queue_x }),
    );

    j.step("Every way out of practice and the tours keeps real keyboard shortcuts alive");
    let repo2 = sandbox.fixture_repo("warehouse", &[("README.md", "# warehouse\n")]);
    let imported2 = io
        .handle()
        .block_on(j.call(
            &client,
            Request::ImportProject {
                path: sandbox.as_given(&repo2).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        ))
        .expect("import second project");
    let project2 = text(&imported2, "/path");
    j.alias(&project2, "$PROJECT_2");
    let ws2 = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Second workstream",
    ));
    let ws2_id = text(&ws2, "/item/id");
    j.alias(&ws2_id, "$WS_2");
    let ws3 = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Archived during practice",
    ));
    let ws3_id = text(&ws3, "/item/id");
    j.alias(&ws3_id, "$WS_3");
    let tile2 = format!("projects:{project2}");
    shell.wait(SETTLE, |d| {
        painted(d, &tile2)
            && painted(d, &format!("workstreams:{ws2_id}"))
            && painted(d, &format!("workstreams:{ws3_id}"))
    });
    shell.click(&format!("workstreams:{ws2_id}"));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream" && d["shell"]["route"]["workstream"] == json!(ws2_id)
    });

    let shortcut_works = |shell: &mut Shell| -> bool {
        shell.next_frames(2);
        shell.chord("search.open");
        let (opened, _) = shell.wait(Duration::from_secs(2), |d| {
            d["shell"]["overlay"].is_object() && painted(d, "overlay")
        });
        if !opened {
            return false;
        }
        shell.key("escape");
        let (closed, _) = shell.wait(Duration::from_secs(2), |d| {
            d["shell"]["overlay"].is_null() && !painted(d, "overlay")
        });
        closed
    };

    let enter_practice_from_composer = |shell: &mut Shell, proj: &str, ws_id: &str| {
        let proj = proj.to_string();
        let ws = ws_id.to_string();
        shell.nav(move |n, _, cx| n.go(Route::workstream(&proj, &ws), cx));
        shell.wait(SETTLE, |d| {
            page(d) == "workstream" && d["shell"]["route"]["workstream"] == json!(ws_id)
        });
        shell.nav(|n, window, cx| {
            if let Some(tab) = n.active_view().and_then(|v| SessionTab::of(&v))
                && let Some(c) = tab.read(cx).composer(cx)
            {
                c.update(cx, |c, cx| c.focus(window, cx));
            }
        });
        shell.next_frames(2);
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour.update(cx, |t, cx| t.take_merge_queue_tour(cx));
            });
        });
        shell.wait(SETTLE, |d| {
            at(d, "mq.intro") && tour(d)["practice"] == json!(true)
        });
    };

    let enter_step6 = |shell: &mut Shell, from_whats_new: bool| {
        if from_whats_new {
            let proj = project.clone();
            let ws = real_ws_id.clone();
            shell.nav(move |n, _, cx| n.go(Route::workstream(&proj, &ws), cx));
            shell.wait(SETTLE, |d| {
                page(d) == "workstream" && d["shell"]["route"]["workstream"] == json!(real_ws_id)
            });
            let desktop = shell.desktop.clone();
            let win = shell.window;
            let _ = shell.cx.update_window(win.into(), |_, _, cx| {
                desktop.update(cx, |d, cx| {
                    d.tour.update(cx, |t, cx| t.show_whats_new(cx));
                });
            });
            shell.wait(SETTLE, |d| painted(d, "release-notes"));
            shell.click("release-notes");
            shell.click("release-notes-tours");
            shell.wait(SETTLE, |d| {
                at(d, "mq.intro") && tour(d)["practice"] == json!(true)
            });
        } else {
            enter_practice_from_composer(shell, &project, &real_ws_id);
        }
        shell.click("tour-next");
        shell.wait(SETTLE, |d| at(d, "mq.add"));
        shell.click("tour-try-skip");
        shell.wait(SETTLE, |d| at(d, "mq.order"));
        shell.click("tour-try-skip");
        shell.wait(SETTLE, |d| at(d, "mq.check"));
        shell.click("tour-try-skip");
        shell.wait(SETTLE, |d| at(d, "mq.ok"));
        shell.click("tour-try-skip");
        shell.wait(SETTLE, |d| {
            at(d, "mq.settings") && painted(d, "psettings-check-section")
        });
    };

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click(&format!("workstreams:{ws2_id}"));
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && d["shell"]["route"]["workstream"] == json!(ws2_id)
    });
    let out_other_ws = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click(&format!("projects-lead:{project}"));
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && page(d) == "board"
    });
    let out_board_row = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("rail-home");
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && page(d) == "home"
    });
    let out_home = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("rail-library");
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && page(d) == "library"
    });
    let out_library = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click(&tile2);
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && d["shell"]["route"]["project"] == json!(project2)
    });
    let out_other_project = shortcut_works(&mut shell);

    {
        let proj = project.clone();
        let ws = real_ws_id.clone();
        shell.nav(move |n, _, cx| n.go(Route::workstream(&proj, &ws), cx));
        shell.wait(SETTLE, |d| {
            page(d) == "workstream" && d["shell"]["route"]["workstream"] == json!(real_ws_id)
        });
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour.update(cx, |t, cx| t.show_whats_new(cx));
            });
        });
        shell.wait(SETTLE, |d| painted(d, "release-notes"));
        shell.click("release-notes");
        shell.click("release-notes-tours");
        shell.wait(SETTLE, |d| {
            at(d, "mq.intro") && tour(d)["practice"] == json!(true)
        });
        shell.key("escape");
        shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    }
    let out_whats_new_escape = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("practice-leave");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_leave_practice = shortcut_works(&mut shell);

    shell.click(&format!("projects-lead:{project}"));
    shell.wait(SETTLE, |d| page(d) == "board");
    if painted(&shell.dump(), "lead-dock-minimize") {
        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| d["shell"]["lead"]["dock"] == "closed");
    }
    {
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour.update(cx, |t, cx| t.take_merge_queue_tour(cx));
            });
        });
    }
    shell.wait(SETTLE, |d| {
        at(d, "mq.intro") && painted(d, "practice-leave")
    });
    let leave_pos = shell
        .bounds_of("practice-leave")
        .expect("practice-leave bounds")
        .center();
    shell.click_at(leave_pos);
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && painted(d, "board-new")
    });
    let win = shell.window;
    let _ = shell.cx.update_window(win.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: leave_pos,
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: leave_pos,
                modifiers: Modifiers::default(),
                click_count: 2,
            }),
            cx,
        );
    });
    shell.next_frames(3);
    let no_new_ws_dialog = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            !window.has_active_dialog(cx)
        })
        .unwrap_or(false);
    let out_double_click_leave = no_new_ws_dialog && shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("tour-skip-tour");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_skip_practice = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("tour-pause");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_close_practice = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.key("escape");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_escape_practice = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "mq.add") && painted(d, "tour-try-skip"));
    for _ in 0..6 {
        shell.key("tab");
    }
    shell.key("escape");
    let (six_tabs_escaped, _) = shell.wait(Duration::from_secs(2), |d| {
        tour(d)["practice"] == json!(false)
    });
    let out_six_tabs_escape = six_tabs_escaped && shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    shell.nav(|n, _, cx| {
        n.hosts.update(cx, |h, cx| {
            let file = HostsFile {
                active: Some("remote-switch".to_string()),
                ..Default::default()
            };
            h.request_switch(file, cx);
        });
    });
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false)
            && d["hosts"]["model"]["confirm"]["kind"] == json!("switch")
    });
    shell.key("escape");
    shell.wait(SETTLE, |d| d["hosts"]["model"]["confirm"].is_null());
    let out_server_switch = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &ws3_id);
    io.handle()
        .block_on(j.call(
            &client,
            Request::ArchiveWorkstream {
                id: ws3_id.clone(),
                skip_scripts: false,
            },
        ))
        .expect("archive ws3 during practice");
    shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"].is_null());
    shell.key("escape");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_archived_ws = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    {
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour
                    .update(cx, |t, cx| t.open_tour(TourPath::FirstRun, cx));
            });
        });
    }
    shell.wait(SETTLE, |d| {
        tour(d)["practice"] == json!(false) && at(d, "fr.intro")
    });
    let out_other_tour_live = shortcut_works(&mut shell);
    shell.click("tour-pause");
    shell.wait(SETTLE, |d| tour(d)["active"].is_null());
    let out_lead_close = shortcut_works(&mut shell);

    {
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour.update(cx, |t, cx| t.resume(cx));
            });
        });
    }
    shell.wait(SETTLE, |d| at(d, "fr.intro"));
    shell.key("escape");
    shell.wait(SETTLE, |d| tour(d)["active"].is_null());
    let out_lead_escape = shortcut_works(&mut shell);

    {
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, _, cx| {
            desktop.update(cx, |d, cx| {
                d.tour.update(cx, |t, cx| t.resume(cx));
            });
        });
    }
    shell.wait(SETTLE, |d| at(d, "fr.intro"));
    shell.click("tour-skip-tour");
    shell.wait(SETTLE, |d| tour(d)["active"].is_null());
    let out_lead_skip = shortcut_works(&mut shell);

    enter_step6(&mut shell, true);
    shell.click("tour-next");
    shell.wait(SETTLE, |d| {
        tour(d)["active"].is_null() && d["shell"]["projectSettings"].is_null()
    });
    let out_step6_finish = shortcut_works(&mut shell);

    enter_step6(&mut shell, true);
    shell.click("tour-skip-tour");
    shell.wait(SETTLE, |d| {
        tour(d)["active"].is_null() && d["shell"]["projectSettings"].is_null()
    });
    let out_step6_skip = shortcut_works(&mut shell);

    enter_step6(&mut shell, true);
    shell.click("tour-pause");
    shell.wait(SETTLE, |d| {
        tour(d)["active"].is_null() && d["shell"]["projectSettings"].is_null()
    });
    let out_step6_close = shortcut_works(&mut shell);

    enter_step6(&mut shell, true);
    shell.key("escape");
    shell.wait(SETTLE, |d| {
        tour(d)["active"].is_null() && d["shell"]["projectSettings"].is_null()
    });
    let out_step6_escape = shortcut_works(&mut shell);

    enter_practice_from_composer(&mut shell, &project, &real_ws_id);
    {
        let desktop = shell.desktop.clone();
        let win = shell.window;
        let _ = shell.cx.update_window(win.into(), |_, window, cx| {
            desktop.update(cx, |d, cx| {
                d.open_setup(SetupStart::At(SetupStep::Thoughts), window, cx);
            });
        });
    }
    shell.wait(SETTLE, |d| {
        !d["setup"].is_null() && painted(d, "setup-skip")
    });
    shell.click("setup-skip");
    shell.wait(SETTLE, |d| d["setup"].is_null());
    shell.key("escape");
    shell.wait(SETTLE, |d| tour(d)["practice"] == json!(false));
    let out_setup = shortcut_works(&mut shell);

    j.guard(
        "every way out of practice, Step 6, setup, and Lead tour keeps real shortcuts alive without clicking first",
        out_other_ws
            && out_board_row
            && out_home
            && out_library
            && out_other_project
            && out_whats_new_escape
            && out_leave_practice
            && out_double_click_leave
            && out_skip_practice
            && out_close_practice
            && out_escape_practice
            && out_six_tabs_escape
            && out_server_switch
            && out_archived_ws
            && out_other_tour_live
            && out_lead_close
            && out_lead_escape
            && out_lead_skip
            && out_step6_finish
            && out_step6_skip
            && out_step6_close
            && out_step6_escape
            && out_setup,
        json!({
            "otherWorkstream": out_other_ws,
            "boardRow": out_board_row,
            "home": out_home,
            "library": out_library,
            "otherProject": out_other_project,
            "whatsNewEscape": out_whats_new_escape,
            "leavePractice": out_leave_practice,
            "doubleClickLeave": out_double_click_leave,
            "noNewWsDialog": no_new_ws_dialog,
            "skipPractice": out_skip_practice,
            "closePractice": out_close_practice,
            "escapePractice": out_escape_practice,
            "sixTabsEscaped": six_tabs_escaped,
            "sixTabsEscape": out_six_tabs_escape,
            "serverSwitch": out_server_switch,
            "archivedWorkstream": out_archived_ws,
            "otherTourLive": out_other_tour_live,
            "leadClose": out_lead_close,
            "leadEscape": out_lead_escape,
            "leadSkip": out_lead_skip,
            "step6Finish": out_step6_finish,
            "step6Skip": out_step6_skip,
            "step6Close": out_step6_close,
            "step6Escape": out_step6_escape,
            "setup": out_setup,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use gpui::{Entity, HeadlessAppContext, WindowHandle, size};
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::features::tour::practice::{
        EXPORT_CSV_ID, FASTER_SEARCH_ID, FIX_LOGIN_ID,
    };
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::desktop::settle;
    use hyprlayer_e2e::proxy::Proxy;

    use super::*;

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

    fn save_png(image: &image::RgbaImage, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        image.save(path).expect("save screenshot png");
    }

    struct HeadlessShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl HeadlessShell {
        fn open(io: &Io, sandbox: &Sandbox, tag: &str, width: f32, height: f32) -> Self {
            let proxy_dir = sandbox.root.join(format!("cap-proxy-{tag}"));
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join(format!("cap-desktop-{tag}"));
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let mut config = settle(
                Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile"),
            );
            let _ = std::fs::write(
                config.paths.config.join("native-tour.json"),
                r#"{"version":1,"firstRun":{"status":"done","stepIds":[],"index":0},"mergeQueue":{"status":"new","stepIds":[],"index":0},"lastSeenVersion":"0.11.0","seen":["critters.rings"]}"#,
            );
            config.release = release_split(
                "0.11.0",
                "Pull requests line up in a merge queue, get tested together and merge in order.",
                &[
                    "Finished work is tested together, then merged in order",
                    "Drag a card on the board to queue it or move it",
                    "Drag projects in the rail to reorder them",
                ],
                &[],
            );
            if let Some(notes) = config.release.notes.as_mut() {
                notes.headline = "Meet the".into();
                notes.accent = "merge queue.".into();
            }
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

        fn right_click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Right, cx)
            });
            self.cx.run_until_parked();
        }

        fn key(&mut self, ks: &str) {
            let os = if cfg!(target_os = "macos") {
                gpui::OperatingSystem::Mac
            } else {
                gpui::OperatingSystem::Linux
            };
            let k = gpui::Keystroke::parse_with_os(ks, os).expect("keystroke");
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_keystroke(k, cx)
            });
            self.cx.run_until_parked();
        }

        fn bounds(&mut self, id: &str) -> Bounds<Pixels> {
            self.dump();
            self.cx
                .update(|cx| Tracker::find(cx, id))
                .expect("tracked bounds")
        }

        fn dispatch(&mut self, events: impl IntoIterator<Item = PlatformInput>) {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                for event in events {
                    window.dispatch_event(event, cx);
                }
            });
            self.cx.run_until_parked();
        }

        fn park(&mut self) {
            self.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(600.0), px(700.0)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            })]);
        }

        fn set_theme(&mut self, mode: ThemeMode) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.set_theme(mode), cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn set_zoom(&mut self, steps: u8) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(
                    |a| {
                        a.zoom = 0;
                        for _ in 0..steps {
                            a.zoom = a.zoom_step(true);
                        }
                    },
                    cx,
                );
            });
            self.cx.run_until_parked();
            for _ in 0..4 {
                self.dump();
            }
        }

        fn save(&mut self, out: &Path, name: &str) {
            self.cx.advance_clock(Duration::from_millis(200));
            for _ in 0..3 {
                self.dump();
            }
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, &out.join(format!("{name}.png")));
        }

        fn drag_start(&mut self, from_id: &str, to_pos: Point<Pixels>) -> Point<Pixels> {
            let from = self.bounds(&format!("card:{from_id}")).center();
            let mid = point((from.x + to_pos.x) * 0.5, (from.y + to_pos.y) * 0.5);
            let m = Modifiers::default();
            self.dispatch([
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: from,
                    pressed_button: None,
                    modifiers: m,
                }),
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: from,
                    modifiers: m,
                    click_count: 1,
                    first_mouse: false,
                }),
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: mid,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: m,
                }),
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: to_pos,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: m,
                }),
            ]);
            to_pos
        }

        fn drag_drop(&mut self, to_pos: Point<Pixels>) {
            self.dispatch([PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: to_pos,
                modifiers: Modifiers::default(),
                click_count: 1,
            })]);
        }
    }

    pub fn run() {
        let io = Io::start();
        let mut sandbox = Sandbox::new();
        goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
        let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
        let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
        let _bare = fake_gh::github(&mut sandbox, &gh_state, &repo);
        let specs = [
            ("Cart totals rounding", "cart-totals", 412u32),
            ("Saved addresses", "saved-addresses", 415),
            ("Guest checkout", "guest-checkout", 420),
            ("Order history page", "order-history", 417),
            ("Search filters", "search-filters", 409),
            ("Checkout retries", "checkout-retries", 421),
            ("Gift cards", "gift-cards", 418),
        ];
        for (_, branch, num) in specs {
            sandbox.git(&repo, &["checkout", "--quiet", "-B", branch, "main"]);
            std::fs::write(repo.join(format!("{branch}.txt")), format!("{branch}\n"))
                .expect("write");
            sandbox.git(&repo, &["add", "."]);
            sandbox.git(&repo, &["commit", "--quiet", "-m", branch]);
            sandbox.git(&repo, &["push", "--quiet", "--force", "origin", branch]);
            sandbox.git(&repo, &["checkout", "--quiet", "main"]);
            open_pr(
                &gh_state,
                branch,
                FakePr {
                    base: "main",
                    merge_state: "CLEAN",
                    review_decision: "APPROVED",
                    checks: passing_ci(),
                    ..FakePr::new(num, "OPEN")
                },
            );
        }
        let mut j = Journey::new("gpui_merge_queue_tour_capture", &sandbox);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
        io.handle()
            .block_on(client.set_scripts(
                project.clone(),
                ScriptSettings {
                    check: Some("cargo test".to_string()),
                    ..Default::default()
                },
            ))
            .expect("set check");
        for (title, _, num) in specs {
            let ws = io
                .handle()
                .block_on(create_workstream(&mut j, &client, &project, title));
            let id = text(&ws, "/item/id");
            let _ = io.handle().block_on(client.attach_workstream_pr(id, num));
        }

        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/tour-pics");
        let mut shell = HeadlessShell::open(&io, &sandbox, "main", 1440.0, 900.0);
        let tile = format!("projects:{project}");
        shell.wait(SETTLE, |d| painted(d, &tile));
        shell.click(&tile);
        shell.wait(SETTLE, |d| page(d) == "board");
        shell.set_theme(ThemeMode::Dark);
        shell.park();

        shell.click("quick-settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:tour"));
        shell.save(&out, "tour-01-help");

        shell.click("quick-settings:link:tour");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:tour:merge-queue"));
        shell.save(&out, "tour-02-picker-A");
        shell.set_theme(ThemeMode::Light);
        shell.save(&out, "tour-20-light-picker-A");
        shell.set_theme(ThemeMode::Dark);

        shell.click("quick-settings:tour:merge-queue");
        shell.wait(SETTLE, |d| at(d, "mq.intro") && painted(d, "tour-coach"));
        shell.park();
        shell.save(&out, "tour-06-step-1-start");

        shell.click("tour-next");
        shell.wait(SETTLE, |d| at(d, "mq.add") && painted(d, "tour-highlight"));
        shell.park();
        shell.save(&out, "tour-07-step-2-add");
        shell.set_theme(ThemeMode::Light);
        shell.save(&out, "tour-21-light-step-2-add");
        shell.set_theme(ThemeMode::Dark);

        let fix_b = shell.bounds(&format!("card:{FIX_LOGIN_ID}"));
        let join_to = point(fix_b.center().x, fix_b.bottom() - px(4.0));
        let drop_pos = shell.drag_start(EXPORT_CSV_ID, join_to);
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        shell.save(&out, "tour-08-step-2-add-drag");
        shell.drag_drop(drop_pos);
        shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));

        shell.click("tour-next");
        shell.wait(SETTLE, |d| {
            at(d, "mq.order") && painted(d, "tour-highlight")
        });
        shell.park();
        shell.right_click(&format!("card:{EXPORT_CSV_ID}"));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-next"));
        shell.save(&out, "tour-10-step-3-order-menu");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "menu:merge-next"));

        let top_b = shell.bounds(&format!("card:{FASTER_SEARCH_ID}"));
        let top_to = point(top_b.center().x, top_b.top() + px(8.0));
        let _ = shell.drag_start(EXPORT_CSV_ID, top_to);
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        shell.save(&out, "tour-09-step-3-order-drag");

        shell.key("escape");
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["dragging"].is_null()
        });
        shell.click("practice-leave");
        shell.wait(SETTLE, |d| painted(d, "tour-resume"));
        shell.park();
        shell.save(&out, "tour-16-leave-halfway");

        shell.click("tour-resume");
        shell.wait(SETTLE, |d| painted(d, "tour-resume-resume"));
        shell.save(&out, "tour-17-leave-halfway-menu");
        shell.click("tour-resume");

        shell.click("quick-settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:tour"));
        shell.click("quick-settings:link:tour");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:tour:merge-queue"));
        shell.save(&out, "tour-03-picker-A-resume");

        shell.click("quick-settings:tour:merge-queue");
        shell.wait(SETTLE, |d| {
            at(d, "mq.order") && painted(d, "tour-highlight")
        });
        let top_b = shell.bounds(&format!("card:{FASTER_SEARCH_ID}"));
        let drop_top = shell.drag_start(
            EXPORT_CSV_ID,
            point(top_b.center().x, top_b.top() + px(8.0)),
        );
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        shell.drag_drop(drop_top);
        shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));

        shell.click("tour-next");
        shell.wait(SETTLE, |d| {
            at(d, "mq.check") && painted(d, "tour-highlight")
        });
        shell.park();
        shell.save(&out, "tour-11-step-4-check");

        shell.cx.advance_clock(Duration::from_millis(2000));
        shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
        shell.park();
        shell.save(&out, "tour-12-step-4-check-failed");

        shell.click("tour-next");
        shell.wait(SETTLE, |d| {
            at(d, "mq.ok")
                && tour(d)["active"]["target"] == json!("queue-cards:waiting")
                && painted(d, "tour-highlight")
        });
        shell.park();
        shell.save(&out, "tour-13-step-5-ok");

        shell.click(&format!("card-merge-ok:{EXPORT_CSV_ID}"));
        shell.wait(SETTLE, |d| {
            tour(d)["active"]["tryIt"] == json!("done")
                && tour(d)["active"]["target"] == json!("queue-cards:merged")
                && painted(d, "tour-highlight")
        });
        shell.park();
        shell.save(&out, "tour-14-step-5-merged");

        shell.click("tour-next");
        shell.wait(SETTLE, |d| {
            at(d, "mq.settings")
                && painted(d, "psettings-check-section")
                && painted(d, "tour-highlight")
                && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!("cargo test")
        });
        shell.park();
        shell.save(&out, "tour-15-step-6-settings");

        shell.click("tour-next");
        shell.wait(SETTLE, |d| {
            tour(d)["mergeQueue"]["status"] == json!("done")
                && d["shell"]["projectSettings"].is_null()
        });
        shell.park();
        shell.save(&out, "tour-18-finished");

        shell.click("quick-settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:whats-new"));
        shell.click("quick-settings:link:whats-new");
        shell.wait(SETTLE, |d| painted(d, "release-notes"));
        shell.park();
        shell.save(&out, "tour-19-whats-new");
        shell.set_theme(ThemeMode::Light);
        shell.save(&out, "tour-22-light-whats-new");
        shell.set_theme(ThemeMode::Dark);
        shell.click("release-notes-dismiss");
        shell.wait(SETTLE, |d| !painted(d, "release-notes"));

        let capture_lead = |s: &mut HeadlessShell, prefix: &str, j: &mut Journey| {
            s.click("quick-settings");
            s.wait(SETTLE, |d| painted(d, "quick-settings:link:tour"));
            s.click("quick-settings:link:tour");
            s.wait(SETTLE, |d| painted(d, "quick-settings:tour:lead-engineer"));
            s.click("quick-settings:tour:lead-engineer");
            s.wait(SETTLE, |d| at(d, "fr.intro") && painted(d, "tour-coach"));
            s.park();
            s.save(&out, &format!("{prefix}01-intro"));

            s.click("tour-next");
            s.wait(SETTLE, |d| at(d, "fr.how") && painted(d, "tour-coach"));
            s.park();
            s.save(&out, &format!("{prefix}02-how"));

            s.click("tour-next");
            s.wait(SETTLE, |d| at(d, "fr.open") && painted(d, "tour-highlight"));
            s.park();
            s.save(&out, &format!("{prefix}03-open"));

            s.click("tour-try-skip");
            s.wait(SETTLE, |d| {
                at(d, "fr.prompt") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}04-prompt"));

            s.click("tour-use-prompt");
            s.key("enter");
            s.wait(LEAD_START, |d| {
                d["shell"]["lead"]["ask"] == json!("")
                    && tour(d)["active"]["tryIt"] == json!("done")
            });
            s.click("tour-next");
            s.wait(SETTLE, |d| {
                at(d, "fr.expand") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}05-expand"));

            s.click("lead-dock-expand");
            s.wait(SETTLE, |d| {
                tour(d)["active"]["tryIt"] == json!("done")
                    && d["shell"]["lead"]["dock"] == json!("open")
            });
            s.click("tour-next");
            s.wait(SETTLE, |d| {
                at(d, "fr.handoff") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}06-handoff"));

            let d_lead = s.wait(SETTLE, |d| d["shell"]["lead"]["session"].is_string());
            let lead_session = text(&d_lead, "/shell/lead/session");
            io.handle()
                .block_on(set_level(j, &client, AgentControlLevel::Full));
            let env = io
                .handle()
                .block_on(wait_agent_env(&sandbox, &lead_session, SETTLE));
            let mut mcp = io.handle().block_on(async {
                let mut mcp = McpDriver::start(&env, false);
                mcp.initialize("2025-06-18").await;
                mcp
            });
            let task_ws = text(
                &parsed_tool(&io.handle().block_on(mcp.call(
                    "create_workstream",
                    json!({ "title": format!("Tour check {prefix}") }),
                ))),
                "/id",
            );
            s.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
            let task_agent = text(
                &parsed_tool(&io.handle().block_on(mcp.call(
                    "spawn_agent",
                    json!({ "prompt": "Tour check task", "workstream_id": task_ws }),
                ))),
                "/sessionId",
            );
            s.wait(SETTLE, |d| {
                d["lists"]["sessions"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r["key"] == json!(task_agent)))
            });
            s.click("tour-next");
            s.wait(SETTLE, |d| {
                at(d, "fr.agent") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}07-agent"));

            s.click("tour-next");
            s.wait(SETTLE, |d| {
                at(d, "fr.stats") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}08-stats"));

            s.click("tour-next");
            s.wait(SETTLE, |d| {
                at(d, "fr.report") && painted(d, "tour-highlight")
            });
            s.park();
            s.save(&out, &format!("{prefix}09-report"));

            io.handle()
                .block_on(j.call(
                    &client,
                    Request::ArchiveWorkstream {
                        id: task_ws,
                        skip_scripts: false,
                    },
                ))
                .expect("archive capture task workstream");
            s.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
            s.click("tour-next");
            s.wait(SETTLE, |d| tour(d)["firstRun"]["status"] == json!("done"));
        };

        capture_lead(&mut shell, "lead-", &mut j);

        drop(shell);
        let mut tight = HeadlessShell::open(&io, &sandbox, "tight", 1180.0, 620.0);
        tight.wait(SETTLE, |d| painted(d, &tile));
        tight.click(&tile);
        tight.wait(SETTLE, |d| page(d) == "board");
        tight.set_theme(ThemeMode::Dark);
        tight.park();
        tight.click("quick-settings");
        tight.wait(SETTLE, |d| painted(d, "quick-settings:link:tour"));
        tight.click("quick-settings:link:tour");
        tight.wait(SETTLE, |d| painted(d, "quick-settings:tour:merge-queue"));
        tight.click("quick-settings:tour:merge-queue");
        tight.wait(SETTLE, |d| at(d, "mq.intro") && painted(d, "tour-coach"));
        tight.park();
        tight.save(&out, "tour-tight-1180-step-1-start");
        tight.click("tour-next");
        tight.wait(SETTLE, |d| at(d, "mq.add") && painted(d, "tour-highlight"));
        tight.park();
        tight.save(&out, "tour-tight-1180-step-2-add");
        tight.click("tour-try-skip");
        tight.wait(SETTLE, |d| {
            at(d, "mq.order") && painted(d, "tour-highlight")
        });
        tight.park();
        tight.save(&out, "tour-tight-1180-step-3-order");
        tight.click("tour-try-skip");
        tight.wait(SETTLE, |d| {
            at(d, "mq.check") && painted(d, "tour-highlight")
        });
        tight.park();
        tight.save(&out, "tour-tight-1180-step-4-check");
        tight.click("tour-try-skip");
        tight.wait(SETTLE, |d| {
            at(d, "mq.ok")
                && painted(d, &format!("card-merge-ok:{EXPORT_CSV_ID}"))
                && painted(d, "tour-highlight")
        });
        tight.park();
        tight.save(&out, "tour-tight-1180-step-5-ok");
        tight.click(&format!("card-merge-ok:{EXPORT_CSV_ID}"));
        tight.wait(SETTLE, |d| {
            tour(d)["active"]["target"] == json!("queue-cards:merged")
                && painted(d, "tour-highlight")
        });
        tight.park();
        tight.save(&out, "tour-tight-1180-step-5-merged");
        tight.set_zoom(3);
        tight.wait(SETTLE, |d| painted(d, "tour-highlight"));
        tight.save(&out, "tour-tight-1180-zoom3-step-5-merged");
        tight.set_zoom(0);
        tight.click("tour-next");
        tight.wait(SETTLE, |d| {
            at(d, "mq.settings")
                && painted(d, "psettings-check-section")
                && painted(d, "tour-highlight")
                && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!("cargo test")
        });
        tight.park();
        tight.save(&out, "tour-tight-1180-step-6-settings");
        tight.set_zoom(3);
        tight.wait(SETTLE, |d| painted(d, "tour-highlight"));
        tight.save(&out, "tour-tight-1180-zoom3-step-6-settings");
        tight.set_zoom(0);
        tight.click("tour-next");
        tight.wait(SETTLE, |d| {
            tour(d)["mergeQueue"]["status"] == json!("done")
                && d["shell"]["projectSettings"].is_null()
        });
        capture_lead(&mut tight, "lead-tight-1180-", &mut j);

        eprintln!("saved tour captures to {}", out.display());
    }
}
