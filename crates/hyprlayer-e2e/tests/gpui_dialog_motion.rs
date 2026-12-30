//! Dialogs open in place, as Discover's does: the Archive and Project settings boxes paint at their
//! settled position on the first frame, not dropping from the window top, and draw nothing once
//! settled. Needs `--features gpui`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Bounds, Pixels, point, px};
use gpui_component::WindowExt as _;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, json, text};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::theme::tokens;

const SETTLE: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(2);
const FRAME: Duration = Duration::from_millis(16);
const HANDS_BACK: Duration = Duration::from_millis(500);
const IDLE_FRAMES: usize = 20;

fn top(b: Option<Bounds<Pixels>>) -> Option<f32> {
    b.map(|b| f32::from(b.origin.y))
}

/// Delivers frames on the test clock until none is asked for, then draws the settled one.
fn settle(shell: &mut Shell) -> bool {
    let deadline = Instant::now() + SETTLE;
    let settled = std::iter::from_fn(|| {
        (Instant::now() < deadline).then(|| {
            std::thread::sleep(FRAME);
            shell.advance_clock(FRAME);
            shell.next_frames(1) == 0
        })
    })
    .any(|done| done);
    shell.ask(json!({ "op": "state" }));
    settled
}

/// `id`'s top on the dialog's first frame and once settled.
fn opening(shell: &mut Shell, id: &str) -> (Option<f32>, Option<f32>) {
    let first = top(shell.bounds_of(id));
    let settled = settle(shell).then(|| top(shell.bounds_of(id))).flatten();
    (first, settled)
}

/// Frames asked for across an idle gap after the dialog settled.
fn idle_frames(shell: &mut Shell) -> usize {
    shell.wait(QUIET, |_| false);
    shell.next_frames(IDLE_FRAMES)
}

fn close(shell: &mut Shell, id: &str) -> bool {
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, id)).0
}

fn chord_works(shell: &mut Shell) -> (bool, bool) {
    shell.wait(HANDS_BACK, |_| false);
    let handled = shell.chord("search.open").1;
    let opened = handled && shell.wait(SETTLE, |d| painted(d, "search")).0;
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    (handled, opened && closed)
}

#[test]
fn gpui_dialog_motion() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_dialog_motion", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    j.alias(&project, "$PROJECT");
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Motion"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);

    j.step("the project page settles");
    let row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let card = format!("workstreams:{ws}");
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, &card));
    j.guard(
        "its workstream is painted",
        listed && shown,
        json!({ "card": "workstreams:$WS" }),
    );

    j.step("the Archive dialog opens from the card's menu");
    shell.right_click(&card);
    let (menu, _) = shell.wait(SETTLE, |d| painted(d, "menu:archive"));
    shell.click("menu:archive");
    let (first, settled) = opening(&mut shell, "archive-confirm");
    j.guard(
        "its box is in place on the first frame",
        menu && first.is_some() && first == settled,
        json!({ "moved": first.zip(settled).map(|(a, b)| b - a) }),
    );
    let idle = idle_frames(&mut shell);
    j.guard(
        "it draws no frames once settled",
        idle == 0,
        json!({ "asked": idle }),
    );
    j.guard(
        "Escape closes it",
        close(&mut shell, "archive-confirm"),
        json!({}),
    );
    let archive = chord_works(&mut shell);

    j.step("Rename opens from the same menu, and shortcuts work once either is cancelled");
    shell.right_click(&card);
    let (menu, _) = shell.wait(SETTLE, |d| painted(d, "menu:rename"));
    shell.click("menu:rename");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "rename-workstream"));
    let closed = close(&mut shell, "rename-workstream");
    let rename = chord_works(&mut shell);
    j.guard(
        "the search chord opens its palette after a cancelled Archive and a cancelled Rename",
        menu && asked && closed && archive == (true, true) && rename == (true, true),
        json!({ "archive": archive, "rename": rename }),
    );

    j.step("Project settings opens");
    let path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
    let first = shell.bounds_of("psettings");
    let window = f32::from(shell.bounds().size.height);
    let offset = first.map(|b| f32::from(b.center().y) - window / 2.0);
    j.guard(
        "its box is centred on the first frame",
        offset.is_some_and(|o| o.abs() <= 1.0),
        json!({ "offCentre": offset }),
    );
    let settled = settle(&mut shell);
    let idle = idle_frames(&mut shell);
    j.guard(
        "it draws no frames once settled",
        settled && idle == 0,
        json!({ "asked": idle }),
    );
    j.guard(
        "Escape closes it",
        close(&mut shell, "psettings"),
        json!({}),
    );

    j.step("create, rename and remove dialogs reopen during their fade-out");
    let reopen_during_fade = |shell: &mut Shell,
                              id: &str,
                              field: &str,
                              open: &dyn Fn(&mut Shell)|
     -> (bool, bool, bool) {
        open(shell);
        let (opened, _) = shell.wait(SETTLE, |d| painted(d, id));
        shell.key("escape");
        shell.advance_clock(FRAME);
        shell.next_frames(1);
        open(shell);
        let settled = settle(shell);
        let state = shell.ask(json!({ "op": "state" }));
        let reopened = painted(&state, id) && !state["shell"][field].is_null();
        let closed = close(shell, id);
        (opened, settled && reopened, closed)
    };
    let create = reopen_during_fade(&mut shell, "create-heading", "createWorkstream", &|shell| {
        shell.nav(|n, window, cx| n.new_workstream(window, cx));
    });
    let ws_for_rename = ws.clone();
    let rename = reopen_during_fade(
        &mut shell,
        "rename-workstream",
        "renameWorkstream",
        &move |shell| {
            let id = ws_for_rename.clone();
            shell.nav(move |n, window, cx| n.rename_dialog(&id, "Motion", window, cx));
        },
    );
    let path_for_remove = project.clone();
    let remove = reopen_during_fade(
        &mut shell,
        "remove-project",
        "removeProject",
        &move |shell| {
            let path = path_for_remove.clone();
            shell.nav(move |n, window, cx| n.remove_project_dialog(&path, window, cx));
        },
    );
    j.guard(
        "all three dialogs reopen cleanly when triggered during fade-out",
        create == (true, true, true)
            && rename == (true, true, true)
            && remove == (true, true, true),
        json!({ "create": create, "rename": rename, "remove": remove }),
    );

    j.step("scrim fades without flash on open, close, replace and stack");
    let scrim_quads = |shell: &mut Shell| -> Vec<f32> {
        shell.ask(json!({ "op": "state" }));
        let win = shell.bounds().size;
        shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                let surface = tokens(cx).surface;
                let scale = window.scale_factor();
                let min_w = f32::from(win.width) * scale - 4.0;
                let min_h = f32::from(win.height) * scale - 4.0;
                window
                    .painted_quads()
                    .iter()
                    .filter(|q| {
                        let b = q.bounds;
                        b.size.width.as_f32() >= min_w && b.size.height.as_f32() >= min_h
                    })
                    .filter_map(|q| {
                        q.background.as_solid().filter(|c| {
                            c.a > 0.0
                                && c.a < 0.99
                                && (c.h - surface.h).abs() < 0.01
                                && (c.s - surface.s).abs() < 0.01
                                && (c.l - surface.l).abs() < 0.01
                        })
                    })
                    .map(|c| c.a)
                    .collect()
            })
            .unwrap_or_default()
    };
    let sample_scrim = |shell: &mut Shell| -> (usize, f32) {
        let qs = scrim_quads(shell);
        (qs.len(), qs.first().copied().unwrap_or(0.0))
    };
    let sample_frames = |shell: &mut Shell, count: usize| -> Vec<(usize, f32)> {
        (0..count)
            .map(|i| {
                (i > 0).then(|| {
                    shell.advance_clock(FRAME);
                    shell.next_frames(1);
                });
                sample_scrim(shell)
            })
            .collect()
    };

    let before_open = sample_scrim(&mut shell);
    shell.nav(|n, window, cx| n.new_workstream(window, cx));
    let _ = shell.wait(SETTLE, |d| painted(d, "create-heading"));
    let open_first = sample_scrim(&mut shell);
    let _ = settle(&mut shell);
    let open_settled = sample_scrim(&mut shell);

    shell.key("escape");
    let close_frames = sample_frames(&mut shell, 14);
    let close_monotonic = close_frames.windows(2).all(|w| w[1].1 <= w[0].1 + 0.001)
        && close_frames
            .first()
            .is_some_and(|(n, a)| *n == 1 && (*a - 0.7).abs() < 0.05)
        && close_frames.iter().any(|(_, a)| *a > 0.05 && *a < 0.65)
        && close_frames
            .last()
            .is_some_and(|(n, a)| *n == 0 && *a == 0.0);
    let close_idle = idle_frames(&mut shell);

    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            hyprlayer_ui::dialog::open(window, cx, |d, w, _| sized(d, Size::Sm, w).title("First"));
        });
    let _ = settle(&mut shell);
    let stack_one = sample_scrim(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            hyprlayer_ui::dialog::open(window, cx, |d, w, _| sized(d, Size::Sm, w).title("Second"));
        });
    let _ = settle(&mut shell);
    let stack_two = sample_scrim(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.close_dialog(cx));
    let stack_pop_frames = sample_frames(&mut shell, 5);
    let stack_steady = stack_one.0 == 1
        && (stack_one.1 - 0.7).abs() < 0.02
        && stack_two.0 == 1
        && (stack_two.1 - 0.7).abs() < 0.02
        && stack_pop_frames
            .iter()
            .all(|(n, a)| *n == 1 && (*a - 0.7).abs() < 0.02);

    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.close_dialog(cx);
            hyprlayer_ui::dialog::open(window, cx, |d, w, _| {
                sized(d, Size::Sm, w).title("Replaced")
            });
        });
    let replace_same_tick = sample_scrim(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.close_dialog(cx));
    shell.advance_clock(Duration::from_millis(48));
    shell.next_frames(1);
    let mid_exit = sample_scrim(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            hyprlayer_ui::dialog::open(window, cx, |d, w, _| {
                sized(d, Size::Sm, w).title("Reopened")
            });
        });
    let reopen_frames = sample_frames(&mut shell, 10);
    let reopen_smooth = mid_exit.0 == 1
        && mid_exit.1 > 0.05
        && mid_exit.1 < 0.68
        && reopen_frames.windows(2).all(|w| w[1].1 + 0.001 >= w[0].1)
        && reopen_frames.iter().all(|(n, a)| *n == 1 && *a > 0.05)
        && reopen_frames
            .last()
            .is_some_and(|(n, a)| *n == 1 && (*a - 0.7).abs() < 0.02);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.close_all_dialogs(cx)
        });
    let _ = settle(&mut shell);

    j.guard(
        "open, close, stack and replace keep dimming smooth with zero flash",
        before_open == (0, 0.0)
            && open_first.0 == 1
            && (open_first.1 - 0.7).abs() < 0.02
            && open_settled.0 == 1
            && (open_settled.1 - 0.7).abs() < 0.02
            && close_monotonic
            && close_idle == 0
            && stack_steady
            && replace_same_tick.0 == 1
            && (replace_same_tick.1 - 0.7).abs() < 0.02
            && reopen_smooth,
        json!({
            "open": [before_open.0, open_first.0, open_settled.0],
            "closeMonotonic": close_monotonic,
            "closeIdle": close_idle,
            "stackSteady": stack_steady,
            "replaceSameTick": replace_same_tick.0,
            "reopenSmooth": reopen_smooth,
        }),
    );

    j.step("fractional scale with client inset keeps dialogs, sheets and backdrops blocking every edge");
    let configure = |shell: &mut Shell, scale: f32, width: f32, height: f32| {
        shell.resize(width, height);
        let _ = shell.cx.update_window(shell.window.into(), |_, window, _| {
            window.set_client_inset(px(20.0));
            window.set_scale_factor(scale);
        });
        shell.ask(json!({ "op": "state" }));
    };
    let on_board = |shell: &mut Shell| {
        shell.ask(json!({ "op": "state" }))["shell"]["route"]["page"] == "board"
    };
    let has_dialog = |shell: &mut Shell| {
        shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                window.has_active_dialog(cx)
            })
            .unwrap_or(false)
    };
    let has_sheet = |shell: &mut Shell| {
        shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                window.has_active_sheet(cx)
            })
            .unwrap_or(false)
    };

    configure(&mut shell, 1.6, 1583.0, 1303.0);
    let home_y = shell
        .bounds_of("rail-home")
        .map(|b| b.center().y)
        .expect("rail-home painted");
    let left_strip = point(px(14.0), home_y);
    let gear_x = shell
        .bounds_of("quick-settings")
        .map(|b| b.center().x)
        .expect("quick-settings painted");
    let win_size = shell.bounds().size;

    let closed_cb = Rc::new(Cell::new(0usize));
    let closed_flag = closed_cb.clone();
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            let flag = closed_flag.clone();
            hyprlayer_ui::dialog::open(window, cx, move |d, w, _| {
                let flag = flag.clone();
                sized(d, Size::Sm, w)
                    .title("Closable")
                    .on_close(move |_, _, _| flag.set(flag.get() + 1))
            });
        });
    let _ = settle(&mut shell);
    shell.click_at(point(gear_x, px(8.0)));
    let top_blocked = !painted(&shell.ask(json!({ "op": "state" })), "quick-settings:panel")
        && has_dialog(&mut shell);
    shell.click_at(left_strip);
    let _ = settle(&mut shell);
    let left_swallowed = has_dialog(&mut shell) && on_board(&mut shell) && closed_cb.get() == 0;
    shell.click_at(point(px(100.0), px(300.0)));
    let _ = settle(&mut shell);
    let dimmed_closed = !has_dialog(&mut shell) && on_board(&mut shell) && closed_cb.get() == 1;

    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            hyprlayer_ui::dialog::open(window, cx, |d, w, _| {
                sized(d, Size::Sm, w)
                    .title("Locked")
                    .overlay_closable(false)
                    .keyboard(false)
            });
        });
    let _ = settle(&mut shell);
    shell.click_at(left_strip);
    shell.click_at(point(px(100.0), px(300.0)));
    let _ = settle(&mut shell);
    let locked_stayed_open = has_dialog(&mut shell) && on_board(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.close_dialog(cx));
    let _ = settle(&mut shell);

    shell.nav(|n, window, cx| n.new_workstream(window, cx));
    let _ = shell.wait(SETTLE, |d| painted(d, "create-heading"));
    let _ = settle(&mut shell);
    shell.click_at(point(px(1582.5), px(300.0)));
    let (right_closed, _) = shell.wait(SETTLE, |d| !painted(d, "create-heading"));

    shell.nav(|n, window, cx| n.new_workstream(window, cx));
    let _ = shell.wait(SETTLE, |d| painted(d, "create-heading"));
    let _ = settle(&mut shell);
    shell.click_at(point(px(300.0), px(1302.5)));
    let (bottom_closed, _) = shell.wait(SETTLE, |d| !painted(d, "create-heading"));

    shell.click("quick-settings");
    let (qs_opened, _) = shell.wait(SETTLE, |d| painted(d, "quick-settings:panel"));
    let qs_inside = shell
        .bounds_of("quick-settings:panel")
        .is_some_and(|b| b.left() >= px(0.0) && b.right() <= win_size.width);
    shell.click_at(left_strip);
    let (qs_closed, _) = shell.wait(SETTLE, |d| !painted(d, "quick-settings:panel"));
    let qs_stayed = on_board(&mut shell);

    shell.click("project-picker");
    let (picker_opened, _) = shell.wait(SETTLE, |d| painted(d, "project-picker-menu"));
    shell.click_at(point(px(1582.5), px(300.0)));
    let (picker_right_closed, _) = shell.wait(SETTLE, |d| !painted(d, "project-picker-menu"));
    shell.click("project-picker");
    let _ = shell.wait(SETTLE, |d| painted(d, "project-picker-menu"));
    shell.click_at(left_strip);
    let (picker_left_closed, _) = shell.wait(SETTLE, |d| !painted(d, "project-picker-menu"));
    let picker_stayed = on_board(&mut shell);

    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.open_sheet(cx, |s, _, _| s.title("Sheet"));
        });
    let _ = settle(&mut shell);
    let sheet_open = has_sheet(&mut shell);
    shell.click_at(left_strip);
    let _ = settle(&mut shell);
    let sheet_strip_swallowed = has_sheet(&mut shell) && on_board(&mut shell);
    shell.click_at(point(px(100.0), px(300.0)));
    let _ = settle(&mut shell);
    let sheet_dimmed_closed = !has_sheet(&mut shell) && on_board(&mut shell);

    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.open_sheet(cx, |s, _, _| {
                s.title("Locked sheet").overlay_closable(false)
            });
        });
    let _ = settle(&mut shell);
    shell.click_at(left_strip);
    shell.click_at(point(px(100.0), px(300.0)));
    let _ = settle(&mut shell);
    let locked_sheet_stayed = has_sheet(&mut shell) && on_board(&mut shell);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| window.close_sheet(cx));
    let _ = settle(&mut shell);

    configure(&mut shell, 1.0, 1583.0, 1303.0);
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.open_sheet(cx, |s, _, _| s.title("Sheet 1x"));
        });
    let _ = settle(&mut shell);
    shell.click_at(point(px(100.0), px(300.0)));
    let _ = settle(&mut shell);
    let sheet_1x_closed = !has_sheet(&mut shell) && on_board(&mut shell);

    let scale_checks: Vec<(f32, bool)> = [
        (1.0_f32, 1583.0, 1303.0),
        (1.25, 1599.0, 1299.0),
        (1.5, 1583.0, 1301.0),
        (2.0, 1584.0, 1302.0),
    ]
    .into_iter()
    .map(|(scale, width, height)| {
        configure(&mut shell, scale, width, height);
        shell.nav(|n, window, cx| n.new_workstream(window, cx));
        let (ok_open, _) = shell.wait(SETTLE, |d| painted(d, "create-heading"));
        let _ = settle(&mut shell);
        shell.click_at(point(gear_x, px(8.0)));
        let title_kept = !painted(&shell.ask(json!({ "op": "state" })), "quick-settings:panel")
            && has_dialog(&mut shell);
        shell.click_at(left_strip);
        let _ = settle(&mut shell);
        let stayed_after_strip = on_board(&mut shell);
        let closed_by_dim = match has_dialog(&mut shell) {
            true => {
                shell.click_at(point(px(100.0), px(300.0)));
                let (ok_close, _) = shell.wait(SETTLE, |d| !painted(d, "create-heading"));
                ok_close
            }
            false => true,
        };
        (
            scale,
            ok_open && title_kept && stayed_after_strip && closed_by_dim && on_board(&mut shell),
        )
    })
    .collect();
    let all_scales = scale_checks.iter().all(|(_, ok)| *ok);

    configure(&mut shell, 1.6, 1583.0, 1303.0);
    shell.click_at(left_strip);
    let (bare_strip_went_home, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == "home");

    j.guard(
        "dialog, sheet and backdrops block every edge across scales",
        top_blocked
            && left_swallowed
            && dimmed_closed
            && locked_stayed_open
            && right_closed
            && bottom_closed
            && qs_opened
            && qs_inside
            && qs_closed
            && qs_stayed
            && picker_opened
            && picker_right_closed
            && picker_left_closed
            && picker_stayed
            && sheet_open
            && sheet_strip_swallowed
            && sheet_dimmed_closed
            && locked_sheet_stayed
            && sheet_1x_closed
            && all_scales
            && bare_strip_went_home,
        json!({
            "dialog": [
                top_blocked,
                left_swallowed,
                dimmed_closed,
                locked_stayed_open,
                right_closed,
                bottom_closed
            ],
            "popover": [qs_opened, qs_inside, qs_closed, qs_stayed],
            "picker": [picker_opened, picker_right_closed, picker_left_closed, picker_stayed],
            "sheet": [
                sheet_open,
                sheet_strip_swallowed,
                sheet_dimmed_closed,
                locked_sheet_stayed,
                sheet_1x_closed
            ],
            "scales": scale_checks,
            "bareStripWentHome": bare_strip_went_home,
        }),
    );

    shell.quit();
    j.finish();
}
