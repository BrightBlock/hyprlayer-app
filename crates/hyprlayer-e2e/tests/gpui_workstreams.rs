//! `workstream_lifecycle` through the GPUI shell: create from the
//! dialog, drive every tab and pane chord, rename, cycle the stage, and archive from the
//! sidebar's menu, asserting the sidebar, the board and the tab tree the user sees. Needs
//! `--features gpui`.

use std::time::Duration;

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AnyView, App, AppContext as _, Context, IntoElement, Render, Window, div};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::tabs::kinds::{self, TabKind, TabPlace, TabUpdate};
use hyprlayer_desktop::tabs::tree::{Dir, TabSpec};
use hyprlayer_e2e::desktop::{Shell, active_title, page, painted, panes, sidebar_line};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json, text};

const SETTLE: Duration = Duration::from_secs(30);

fn route_ws(dump: &Value) -> Option<String> {
    dump["shell"]["route"]["workstream"]
        .as_str()
        .map(str::to_string)
}

fn tab_counts(dump: &Value) -> Vec<usize> {
    panes(dump).iter().map(|(_, t, _)| t.len()).collect()
}

#[test]
fn gpui_workstreams() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_workstreams", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let project_path = project.clone();
    let mut shell = Shell::open(&io, &sandbox);
    // Registered as G5 and G7 will register theirs.
    let probe = Probe::default();
    let (built_tabs, closed_tabs) = (probe.opened.clone(), probe.closed.clone());
    shell.cx.update(|cx| kinds::register("session", probe, cx));

    j.step("the sidebar lists the project and opens its board");
    let row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    j.guard(
        "its row is painted in the sidebar",
        listed,
        json!({ "row": row }),
    );
    let clicked = shell.click(&row);
    let dump = shell.dump();
    j.guard(
        "a click opens the project's board",
        clicked && page(&dump) == "board" && painted(&dump, "board-blank-new"),
        json!({ "route": dump["shell"]["route"] }),
    );
    j.guard(
        "the board has no workstreams yet",
        dump["shell"]["board"]["columns"]
            .as_object()
            .is_some_and(|c| c.values().all(|v| v == &json!([]))),
        json!({ "columns": dump["shell"]["board"]["columns"] }),
    );

    j.step("ws.new opens the create dialog, and Create opens the new workstream");
    let (keystroke, handled) = shell.chord("ws.new");
    let (open, _) = shell.wait(SETTLE, |d| painted(d, "create-submit"));
    // Pressing Enter inside the input must leave the dialog open until submission succeeds.
    shell.key("enter");
    let (closed_on_enter, _) =
        shell.wait(Duration::from_millis(500), |d| !painted(d, "create-submit"));
    let stayed_open = !closed_on_enter;
    // Settle the dialog's 250 ms SlideDown entrance animation across rendered frames before reading bounds.
    for _ in 0..20 {
        shell.cx.executor().advance_clock(Duration::from_millis(16));
        shell.next_frames(1);
    }
    let vh: f32 = shell
        .cx
        .update_window(shell.window.into(), |_, w, _| {
            w.viewport_size().height.into()
        })
        .unwrap_or_default();
    let title_box = shell.bounds_of("create-title");
    let submit_box = shell.bounds_of("create-submit");
    let centered = title_box.zip(submit_box).is_some_and(|(top, bottom)| {
        let mid = (f32::from(top.origin.y) + f32::from(bottom.bottom())) * 0.5;
        vh > 0.0 && (mid - vh * 0.5).abs() < 80.0
    });
    j.note("ws.new", json!(keystroke));
    j.guard(
        "the chord opens the dialog centered and Enter leaves it open",
        handled && open && centered && stayed_open,
        json!({ "centered": centered, "stayedOpen": stayed_open }),
    );
    shell.type_text("GPUI tabs");
    let (_, d_ready) = shell.wait(SETTLE, |d| {
        d["shell"]["createWorkstream"]["primary"]["enabled"] == json!(true)
            && d["shell"]["createWorkstream"]["prefix"].is_string()
    });
    let initial_prefix = d_ready["shell"]["createWorkstream"]["prefix"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    shell.key("tab");
    shell.key("tab");
    shell.key("enter");
    let (prefix_opened_enter, d_prefix_open) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["createWorkstream"]["menu"]["open"] == json!("create-prefix")
            && painted(d, "create-submit")
    });
    let dialog_still_open_after_open = painted(&d_prefix_open, "create-submit")
        && d_prefix_open["shell"]["createWorkstream"]["pending"] == json!(false);
    shell.key("down");
    shell.key("enter");
    let (prefix_picked_enter, d_prefix_picked) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["createWorkstream"]["menu"]["open"].is_null()
            && d["shell"]["createWorkstream"]["prefix"].as_str() != Some(initial_prefix.as_str())
            && painted(d, "create-submit")
    });
    let dialog_still_open_after_pick = painted(&d_prefix_picked, "create-submit")
        && d_prefix_picked["shell"]["createWorkstream"]["pending"] == json!(false);
    let prefix_changed = prefix_picked_enter
        && d_prefix_picked["shell"]["createWorkstream"]["prefix"].as_str()
            != Some(initial_prefix.as_str());
    shell.key("enter");
    let _ = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["createWorkstream"]["menu"]["open"] == json!("create-prefix")
    });
    shell.key("up");
    shell.key("enter");
    let _ = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["createWorkstream"]["menu"]["open"].is_null()
            && d["shell"]["createWorkstream"]["prefix"].as_str() == Some(initial_prefix.as_str())
    });
    j.guard(
        "Enter on the Type of work dropdown opens it and picks a choice without submitting the dialog",
        prefix_opened_enter
            && dialog_still_open_after_open
            && prefix_picked_enter
            && prefix_changed
            && dialog_still_open_after_pick,
        json!({
            "openedEnter": prefix_opened_enter,
            "stayedOpenAfterOpen": dialog_still_open_after_open,
            "pickedEnter": prefix_picked_enter,
            "prefixChanged": prefix_changed,
            "stayedOpenAfterPick": dialog_still_open_after_pick,
        }),
    );
    shell.click("create-submit");
    let (created, dump) = shell.wait(SETTLE, |d| page(d) == "workstream" && route_ws(d).is_some());
    let ws = route_ws(&dump).unwrap_or_default();
    j.alias(&ws, "$WS");
    let (dismissed, _) = shell.wait(SETTLE, |d| {
        d["shell"]["createWorkstream"].is_null() && !painted(d, "create-title")
    });
    j.guard(
        "the workstream opens with one Agent tab",
        created && dismissed && panes(&dump) == vec![(1, vec!["Agent".to_string()], Some(1))],
        json!({ "panes": dump["shell"]["tabs"]["panes"] }),
    );
    let row = format!("workstreams:{ws}");
    let (listed, dump) = shell.wait(SETTLE, |d| painted(d, &row));
    j.guard("its sidebar row is painted", listed, json!({ "row": row }));
    j.guard(
        "the title strip names its project",
        painted(&dump, "titlebar-project"),
        json!({}),
    );

    j.step("the project row's New workstream button opens the dialog and its own tooltip never covers it");
    let add = (shell.dump()["painted"].as_array().into_iter().flatten())
        .find_map(|id| id.as_str().filter(|id| id.starts_with("projects-new:")))
        .unwrap_or_default()
        .to_string();
    let tips = |d: &Value| -> Vec<Value> {
        (d["painted"].as_array().into_iter().flatten())
            .filter(|id| id.as_str().is_some_and(|id| id.starts_with("tooltip:")))
            .cloned()
            .collect()
    };
    let hovered = !shell.hover_tips(&add).is_empty();
    shell.move_to(gpui::point(gpui::px(600.0), gpui::px(300.0)));
    shell.advance_clock(Duration::from_secs(1));
    shell.hover(&add);
    shell.advance_clock(Duration::from_millis(150));
    shell.click(&add);
    let (open, _) = shell.wait(SETTLE, |d| painted(d, "create-title"));
    shell.next_frames(3);
    shell.advance_clock(Duration::from_secs(1));
    let over = tips(&shell.dump());
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| {
        d["shell"]["createWorkstream"].is_null() && !painted(d, "create-title")
    });
    j.guard(
        "a hover shows the tooltip, and a click before it shows leaves the dialog clear",
        hovered && open && over.is_empty() && closed,
        json!({ "hovered": hovered, "open": open, "over": over }),
    );

    j.step("the title bar hides and shows the aside, and its edge resizes it within 380 to 700");
    shell.resize(1180.0, 620.0);
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, "changes-resize"));
    shell.click("titlebar-changes");
    let (hidden, _) = shell.wait(SETTLE, |d| {
        d["shell"]["aside"]["hidden"] == true && !painted(d, "changes")
    });
    shell.click("titlebar-changes");
    let (back, _) = shell.wait(SETTLE, |d| painted(d, "changes-resize"));
    let width = |d: &Value| d["shell"]["aside"]["width"].as_f64().unwrap_or_default();
    // `grab` is where in the 8px handle the pointer takes it, from its centre on the aside's edge.
    let mut drag_to = |grab: f32, dx: f32| {
        let edge = shell
            .bounds_of("changes-resize")
            .expect("the resize handle");
        let (x, y) = (
            f32::from(edge.center().x) + grab,
            f32::from(edge.center().y),
        );
        shell.ask(
            json!({ "op": "drag", "from": { "x": x, "y": y }, "to": { "x": x + dx, "y": y } }),
        );
        shell.dump()
    };
    let wider = width(&drag_to(0.0, -100.0));
    let floor = width(&drag_to(0.0, 400.0));
    // `startEdgeDrag` applies the drag's own delta, so where in the handle it began never counts.
    let offset = width(&drag_to(-3.0, -100.0));
    j.guard(
        "the toggle hides the aside and brings it back; dragging its edge 100 left widens 420 to 520, and far right stops at 380; a grab 3px off the edge still moves it exactly 100",
        shown && hidden && back && wider == 520.0 && floor == 380.0 && offset == 480.0,
        json!({ "wider": wider, "floor": floor, "offGrab": offset }),
    );
    let (kept, _) = shell.wait(SETTLE, |_| {
        saved_width(&sandbox, "aside_width") == Some(480.0)
    });
    j.guard(
        "the dragged width is written once the drag lets go",
        kept,
        json!({ "savedKeys": saved_host_state(&sandbox) }),
    );

    j.step("the projects sidebar's edge drags it within 180 to 360, and the width is saved");
    let mut drag_sidebar = |dx: f32| {
        let edge = shell
            .bounds_of("sidebar-resize")
            .expect("the sidebar handle");
        let (x, y) = (f32::from(edge.center().x), f32::from(edge.center().y));
        shell.ask(
            json!({ "op": "drag", "from": { "x": x, "y": y }, "to": { "x": x + dx, "y": y } }),
        );
        let edge = shell
            .bounds_of("sidebar-resize")
            .expect("the sidebar handle");
        f32::from(edge.center().x) - 60.0
    };
    let wider = drag_sidebar(60.0);
    let ceiling = drag_sidebar(400.0);
    let floor = drag_sidebar(-200.0);
    let restored = drag_sidebar(76.0);
    let (saved, _) = shell.wait(SETTLE, |_| {
        saved_width(&sandbox, "sidebar_width") == Some(256.0)
    });
    j.guard(
        "dragging 60 right widens 256 to 316, it stops at 360 and 180, and the file keeps the last",
        (wider, ceiling, floor, restored) == (316.0, 360.0, 180.0, 256.0) && saved,
        json!({ "wider": wider, "ceiling": ceiling, "floor": floor, "restored": restored }),
    );
    let edge = shell
        .bounds_of("sidebar-resize")
        .expect("the sidebar handle");
    let (x, y) = (f32::from(edge.center().x), f32::from(edge.center().y));
    shell
        .ask(json!({ "op": "drag", "from": { "x": x, "y": y }, "to": { "x": x - 200.0, "y": y } }));
    let (snapped, _) = shell.wait(SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == true && !painted(d, "sidebar-resize")
    });
    shell.chord("view.toggleProjectSidebar");
    let (reopened, _) = shell.wait(SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == false && painted(d, "sidebar-resize")
    });
    let kept = shell
        .bounds_of("sidebar-resize")
        .map(|e| f32::from(e.center().x) - 60.0);
    j.guard(
        "dragged well past its floor the panel snaps shut, and comes back at the width it had",
        snapped && reopened && kept == Some(256.0),
        json!({ "snapped": snapped, "reopened": reopened, "width": kept }),
    );

    j.step(
        "zoomed below 900px the aside is a drawer over the page, and below 640 so is the sidebar",
    );
    let drawer = |d: &Value| d["shell"]["drawer"].as_str().map(str::to_string);
    shell.chord("view.zoomIn");
    shell.chord("view.zoomIn");
    let (narrow, _) = shell.wait(SETTLE, |d| {
        d["shell"]["narrow"] == true && !painted(d, "changes") && painted(d, "projects")
    });
    shell.click("titlebar-changes");
    let (diff, _) = shell.wait(SETTLE, |d| {
        drawer(d).as_deref() == Some("diff")
            && painted(d, "drawer:diff")
            && painted(d, "drawer-scrim")
    });
    // Left of the panel, which now occludes: the scrim's own centre lies under the drawer.
    let scrim = shell.bounds_of("drawer-scrim").expect("the scrim");
    let (x, y) = (f32::from(scrim.left()) + 8.0, f32::from(scrim.center().y));
    shell.ask(json!({ "op": "drag", "from": { "x": x, "y": y }, "to": { "x": x, "y": y } }));
    let (dismissed, _) = shell.wait(SETTLE, |d| {
        drawer(d).is_none() && !painted(d, "drawer:diff")
    });
    shell.chord("view.zoomIn");
    shell.chord("view.zoomIn");
    let (compact, _) = shell.wait(SETTLE, |d| {
        d["shell"]["compact"] == true && !painted(d, "projects")
    });
    shell.chord("view.toggleProjectSidebar");
    let (project, _) = shell.wait(SETTLE, |d| {
        drawer(d).as_deref() == Some("project") && painted(d, "drawer:project")
    });
    shell.chord("view.zoomReset");
    let (docked, _) = shell.wait(SETTLE, |d| {
        drawer(d).is_none() && painted(d, "projects") && painted(d, "changes")
    });
    j.guard(
        "the aside toggle opens a drawer and the scrim closes it; compact, the sidebar toggle opens the projects drawer; zoom 1 docks both again",
        narrow && diff && dismissed && compact && project && docked,
        json!({ "narrow": narrow, "diff": diff, "dismissed": dismissed, "compact": compact, "project": project, "docked": docked }),
    );

    j.step("zoomed, the split button stays in its pane and the title bar's counts clear of the project's name");
    let views = io
        .handle()
        .block_on(client.list_workstreams(project_path.clone(), false))
        .expect("list_workstreams");
    let worktree = std::path::PathBuf::from(&views[0].item.worktree_path);
    std::fs::write(worktree.join("ahead.md"), "ahead\n").expect("write a file");
    sandbox.git(&worktree, &["add", "ahead.md"]);
    sandbox.git(&worktree, &["commit", "-qm", "ahead"]);
    let (counted, _) = shell.wait(SETTLE, |d| painted(d, "titlebar-ahead-behind"));
    let right = |shell: &mut Shell, id: &str| shell.bounds_of(id).map(|b| f32::from(b.right()));
    shell.chord("view.zoomIn");
    let (docked, _) = shell.wait(SETTLE, |d| {
        d["zoom"]["shown"] == 1 && painted(d, "projects") && painted(d, "changes")
    });
    let inside = right(&mut shell, "tab-split:1")
        .zip(right(&mut shell, "pane:1"))
        .is_some_and(|(split, pane)| split <= pane);
    for _ in 0..3 {
        shell.chord("view.zoomIn");
    }
    let (largest, _) = shell.wait(SETTLE, |d| d["shell"]["compact"] == true);
    shell.next_frames(2);
    let clear = right(&mut shell, "titlebar-project")
        .zip(shell.bounds_of("titlebar-ahead-behind"))
        .is_some_and(|(name, counts)| name <= f32::from(counts.left()));
    let long = "a-project-whose-name-is-much-longer-than-the-title-bar-has-room-for";
    let long = sandbox.fixture_repo(long, &[("README.md", "# long\n")]);
    let long = sandbox.as_given(&long).display().to_string();
    let long = io
        .handle()
        .block_on(client.import_project(long, None, None, None, None, None))
        .expect("import_project")
        .path;
    shell.nav(|n, _, cx| n.go(Route::Library, cx));
    let (library, d) = shell.wait(SETTLE, |d| painted(d, "breadcrumb-library"));
    let margin = 8.0 * d["zoom"]["factor"].as_f64().unwrap_or_default() as f32;
    let start = shell.bounds_of("breadcrumb-library").map(|b| b.left());
    shell.nav(|n, _, cx| n.go(Route::project(&long), cx));
    let (named, _) = shell.wait(SETTLE, |d| {
        painted(d, "titlebar-project") && painted(d, "open-in") && !painted(d, "breadcrumb-library")
    });
    shell.next_frames(2);
    let name = shell.bounds_of("titlebar-project");
    let indent = (name.zip(start)).map(|(name, start)| f32::from(name.left() - start) / margin);
    let from_start = indent.is_some_and(|i| (0.0..=1.1).contains(&i));
    let clear_of_actions = (name.zip(shell.bounds_of("open-in")))
        .is_some_and(|(name, open_in)| name.right() <= open_in.left());
    for _ in 0..2 {
        shell.nav(|n, _, cx| n.go_back(cx));
    }
    shell.chord("view.zoomReset");
    let (reset, _) = shell.wait(SETTLE, |d| painted(d, "projects") && painted(d, "changes"));
    j.guard(
        "at one step up with both sides docked, and at the largest zoom, nothing overlaps",
        counted && docked && inside && largest && clear && reset,
        json!({ "splitInPane": inside, "countsClearOfName": clear }),
    );
    j.guard(
        "at the largest zoom a long name takes the room from the bar's start to its buttons",
        library && named && from_start && clear_of_actions,
        json!({ "fromStart": from_start, "clearOfActions": clear_of_actions }),
    );

    j.step("the scrim swallows the click, Escape closes the drawer, it follows the routes that keep it, and the rail opens it off a project page");
    // Narrow first: the Diff drawer's scrim lies over the tab strip, so a click there would
    // reach a pill without `.occlude()`.
    shell.chord("view.zoomIn");
    shell.chord("view.zoomIn");
    shell.chord("tab.new");
    let (two, before) = shell.wait(SETTLE, |d| tab_counts(d) == [2]);
    let held = active_title(&before);
    shell.click("titlebar-changes");
    let (over_strip, _) = shell.wait(SETTLE, |d| {
        painted(d, "drawer-scrim") && painted(d, "drawer:diff") && painted(d, "tab:1:1")
    });
    let covered = !shell.click("tab:1:1");
    let (shut, d) = shell.wait(SETTLE, |d| drawer(d).is_none());
    let occluded = active_title(&d) == held;
    shell.chord("tab.selectLast");
    shell.chord("tab.close");
    let (one, _) = shell.wait(SETTLE, |d| tab_counts(d) == [1]);
    for _ in 0..2 {
        shell.chord("view.zoomIn");
    }
    let (compact, _) = shell.wait(SETTLE, |d| d["shell"]["compact"] == true);
    shell.chord("view.toggleProjectSidebar");
    let (opened, _) = shell.wait(SETTLE, |d| {
        drawer(d).as_deref() == Some("project")
            && painted(d, "drawer:project")
            && painted(d, "drawer-scrim")
    });
    shell.key("escape");
    let (escaped, _) = shell.wait(SETTLE, |d| {
        drawer(d).is_none() && !painted(d, "drawer-scrim") && !painted(d, "drawer:project")
    });
    shell.chord("view.toggleProjectSidebar");
    shell.chord("nav.dashboard");
    let (home, _) = shell.wait(SETTLE, |d| {
        page(d) == "home" && drawer(d).is_none() && !painted(d, "drawer:project")
    });
    shell.chord("nav.library");
    let (library, _) = shell.wait(SETTLE, |d| page(d) == "library" && drawer(d).is_none());
    // `toggleSidebar` on Library is the library drawer's, never the projects panel's.
    shell.chord("view.toggleProjectSidebar");
    let (not_on_library, _) = shell.wait(SETTLE, |d| {
        drawer(d).as_deref() == Some("library") && !painted(d, "drawer:project")
    });
    shell.click(&format!("projects:{project_path}"));
    let (railed, _) = shell.wait(SETTLE, |d| {
        matches!(page(d), "board" | "workstream")
            && drawer(d).as_deref() == Some("project")
            && painted(d, "drawer:project")
    });
    shell.chord("nav.back");
    let (dropped, _) = shell.wait(SETTLE, |d| page(d) == "library" && drawer(d).is_none());
    j.guard(
        "a click over the scrim never reaches the strip beneath, Escape closes the drawer, Home drops it, Library swaps it for its own, the rail opens it, and going back drops it",
        two
            && over_strip
            && covered
            && shut
            && occluded
            && one
            && compact
            && opened
            && escaped
            && home
            && library
            && not_on_library
            && railed
            && dropped,
        json!({
            "occluded": occluded,
            "held": held,
            "escaped": escaped,
            "onHome": home,
            "onLibrary": library,
            "libraryDrawerNotProjects": not_on_library,
            "fromRail": railed,
            "wentBack": dropped,
        }),
    );
    shell.chord("view.zoomReset");
    // Library draws no sidebar, so the page goes back through the shell, not a row.
    let back_to = ws.clone();
    shell.nav(move |n, _, cx| n.open_workstream(&back_to, cx));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && route_ws(d).as_deref() == Some(ws.as_str())
            && painted(d, "pane:1")
    });

    j.step("every tab chord acts on the focused pane");
    let mut chords = serde_json::Map::new();
    let (_, dump) = press(&mut shell, &mut chords, "tab.new");
    let (h2, dump2) = press(&mut shell, &mut chords, "tab.new");
    j.guard(
        "tab.new adds Agent 2 and Agent 3, focused",
        h2 && tab_counts(&dump) == [2] && active_title(&dump2).as_deref() == Some("Agent 3"),
        json!({ "panes": dump2["shell"]["tabs"]["panes"] }),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.select1");
    j.guard(
        "tab.select1 picks the first",
        h && active_title(&d).as_deref() == Some("Agent"),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.selectLast");
    j.guard(
        "tab.selectLast picks the last",
        h && active_title(&d).as_deref() == Some("Agent 3"),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.next");
    j.guard(
        "tab.next wraps to the first",
        h && active_title(&d).as_deref() == Some("Agent"),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.prev");
    j.guard(
        "tab.prev wraps back to the last",
        h && active_title(&d).as_deref() == Some("Agent 3"),
        json!({}),
    );
    let alternate = hyprlayer_desktop::keymap::keystroke(
        "mod+shift+bracketleft",
        hyprlayer_e2e::desktop::mac(),
    );
    let h = shell.key(&alternate);
    let d = shell.dump();
    j.guard(
        "tab.prev's alternate chord works too",
        h && active_title(&d).as_deref() == Some("Agent 2"),
        json!({ "chord": "mod+shift+bracketleft" }),
    );
    for (index, title) in [(2, "Agent 2"), (3, "Agent 3")] {
        let (h, d) = press(&mut shell, &mut chords, &format!("tab.select{index}"));
        j.guard(
            &format!("tab.select{index} picks {title}"),
            h && active_title(&d).as_deref() == Some(title),
            json!({}),
        );
    }
    let (h, d) = press(&mut shell, &mut chords, "tab.archive");
    j.guard(
        "tab.archive keeps the agent tab to reopen",
        h && tab_counts(&d) == [2] && d["shell"]["tabs"]["archived"] == json!([3]),
        json!({ "archived": d["shell"]["tabs"]["archived"] }),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.reopen");
    j.guard(
        "tab.reopen brings it back",
        h && tab_counts(&d) == [3] && active_title(&d).as_deref() == Some("Agent 3"),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.toggleSplit");
    j.guard(
        "tab.toggleSplit splits right with a new tab",
        h && tab_counts(&d) == [3, 1] && active_title(&d).as_deref() == Some("Agent 4"),
        json!({ "panes": d["shell"]["tabs"]["panes"] }),
    );
    let (h, d) = press(&mut shell, &mut chords, "pane.splitDown");
    j.guard(
        "pane.splitDown splits the focused pane down",
        h && tab_counts(&d) == [3, 1, 1] && d["shell"]["tabs"]["focused"] == json!(3),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "pane.focusUp");
    j.guard(
        "pane.focusUp moves to the pane above",
        h && d["shell"]["tabs"]["focused"] == json!(2),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "pane.focusLeft");
    j.guard(
        "pane.focusLeft moves to the first pane",
        h && d["shell"]["tabs"]["focused"] == json!(1),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "pane.focusRight");
    j.guard(
        "pane.focusRight moves back right",
        h && d["shell"]["tabs"]["focused"] == json!(2),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "pane.focusDown");
    j.guard(
        "pane.focusDown moves to the pane below",
        h && d["shell"]["tabs"]["focused"] == json!(3),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "tab.close");
    j.guard(
        "tab.close drops the pane's only tab and its pane",
        h && tab_counts(&d) == [3, 1] && d["shell"]["tabs"]["focused"] == json!(2),
        json!({ "panes": d["shell"]["tabs"]["panes"] }),
    );
    let zoom = |shell: &mut Shell| shell.click("tab-split:2") && shell.click("menu:split:zoom");
    let expanded = zoom(&mut shell);
    let (alone, _) = shell.wait(SETTLE, |d| painted(d, "pane:2") && !painted(d, "pane:1"));
    let restored = zoom(&mut shell);
    let (both, _) = shell.wait(SETTLE, |d| painted(d, "pane:1") && painted(d, "pane:2"));
    j.guard(
        "the split menu expands a pane over its siblings and restores them",
        expanded && alone && restored && both,
        json!({}),
    );
    let expanded = zoom(&mut shell);
    let (alone, _) = shell.wait(SETTLE, |d| !painted(d, "pane:1"));
    let (_, d) = press(&mut shell, &mut chords, "pane.focusLeft");
    let stayed = d["shell"]["tabs"]["focused"] == json!(2) && !painted(&d, "pane:1");
    let restored = zoom(&mut shell);
    j.guard(
        "directional focus is off while a pane is expanded",
        expanded && alone && stayed && restored,
        json!({}),
    );
    let split = shell.right_click("pane:2")
        && shell.wait(SETTLE, |d| painted(d, "menu:split:down")).0
        && shell.click("menu:split:down");
    let (three, _) = shell.wait(SETTLE, |d| tab_counts(d) == [3, 1, 1]);
    let (closed, _) = press(&mut shell, &mut chords, "tab.close");
    j.guard(
        "the split menu splits a pane that has room",
        split && three && closed && shell.wait(SETTLE, |d| tab_counts(d) == [3, 1]).0,
        json!({}),
    );
    shell.nav(|_, window, cx| {
        window.dispatch_action(Box::new(hyprlayer_desktop::keymap::PaneClose), cx)
    });
    let d = shell.dump();
    chords.insert(
        "pane.close".into(),
        json!({ "keystroke": null, "handled": "dispatched" }),
    );
    j.guard(
        "pane.close (no default chord) merges the pane's tabs into its sibling",
        tab_counts(&d) == [4] && d["shell"]["tabs"]["focused"] == json!(1),
        json!({ "panes": d["shell"]["tabs"]["panes"] }),
    );

    j.step("the strip's close-pane button drops a split pane, ending the agents of tabs it never showed");
    // "Hidden" is never a pane's active tab, so it never renders and holds no view.
    let pane_ws = ws.clone();
    shell.nav(move |n, _, cx| {
        let tabs = n.tabs(&pane_ws);
        tabs.split(Dir::Row, TabSpec::agent("Hidden"));
        tabs.append(TabSpec::agent("Shown"));
        n.save();
        cx.notify();
    });
    let (split, d) = shell.wait(SETTLE, |d| tab_counts(d) == [4, 2]);
    let pane = d["shell"]["tabs"]["focused"].as_u64().unwrap_or_default();
    let button = format!("tab-close-pane:{pane}");
    let (offered, _) = shell.wait(SETTLE, |d| painted(d, &button));
    let before = closed_tabs.borrow().len();
    let clicked = shell.click(&button);
    let (gone, d) = shell.wait(SETTLE, |d| tab_counts(d) == [4]);
    let ended: Vec<(String, bool)> = closed_tabs.borrow()[before..].to_vec();
    let both = |title: &str| ended.iter().any(|(t, archived)| t == title && !archived);
    j.guard(
        "both tabs end, the one that never rendered included, and the pane goes",
        split && offered && clicked && gone && both("Hidden") && both("Shown"),
        json!({ "ended": ended, "panes": d["shell"]["tabs"]["panes"] }),
    );

    j.step("an overflowing tab strip scrolls by its chevrons");
    // Enough tabs that the strip cannot show them all; each new one scrolls to the end.
    let added = (0..8).all(|_| shell.chord("tab.new").1);
    let left = "tab-scroll-left:1";
    let (overflows, before) = shell.wait(SETTLE, |d| painted(d, left));
    let active = before["shell"]["tabs"]["panes"][0]["active"].clone();
    let strip = |d: &Value, key: &str| d["shell"]["tabs"]["strips"][0][key].as_f64();
    // A glide moves a step per frame, so settling delivers frames.
    let settle = |shell: &mut Shell| {
        let mut last = None;
        for _ in 0..100 {
            shell.next_frames(1);
            let (_, d) = shell.wait(Duration::from_millis(20), |_| false);
            if last.replace(strip(&d, "x")) == Some(strip(&d, "x")) {
                break;
            }
        }
        shell.dump()
    };
    let nudged = shell.click(left);
    settle(&mut shell);
    let (scrolled, d) = shell.wait(SETTLE, |d| painted(d, "tab-scroll-right:1"));
    j.guard(
        "the left chevron appears, scrolls back, and does not select the tab under it",
        added && overflows && nudged && scrolled
            && d["shell"]["tabs"]["panes"][0]["active"] == active,
        json!({ "active": active, "chevrons": [painted(&d, left), painted(&d, "tab-scroll-right:1")] }),
    );
    // `ScrollableTabs`' `scrollBy({ behavior: "smooth" })`: a glide that ends, not a jump.
    let from = strip(&d, "x").unwrap_or_default();
    let step = strip(&d, "width").unwrap_or_default() * 0.7;
    let to = (from - step).max(-strip(&d, "max").unwrap_or_default());
    let clicked = shell.click("tab-scroll-right:1");
    let trail: Vec<f64> = (0..40)
        .map(|_| {
            shell.next_frames(1);
            let (_, d) = shell.wait(Duration::from_millis(20), |_| false);
            strip(&d, "x").unwrap_or_default()
        })
        .collect();
    let between = trail
        .iter()
        .filter(|x| **x < from - 0.5 && **x > to + 0.5)
        .count();
    let landed = trail.last().is_some_and(|x| (x - to).abs() < 0.5);
    let asked = shell.next_frames(20);
    j.guard(
        "the right chevron glides the strip over several frames, ends 70% of its width on, then asks no frames",
        clicked && between >= 2 && landed && asked == 0,
        json!({ "glided": between >= 2, "landed": landed, "redraws": asked }),
    );
    // `scrollBy` during a smooth scroll steps on from that scroll's target, not from where it is.
    // A glide steps by the clock and the drive's frames come at once, so the left glide has not
    // moved when the right click lands: it starts mid-strip, where the right chevron already shows.
    settle(&mut shell);
    let centred = shell.click(left);
    let d = settle(&mut shell);
    let (start, max) = (
        strip(&d, "x").unwrap_or_default(),
        strip(&d, "max").unwrap_or_default(),
    );
    let step = strip(&d, "width").unwrap_or_default() * 0.7;
    let headed = (start + step).min(0.);
    let back = shell.click(left);
    shell.next_frames(2);
    let (both, mid) = shell.wait(SETTLE, |d| painted(d, "tab-scroll-right:1"));
    let midway = strip(&mid, "x").unwrap_or_default();
    let forth = shell.click("tab-scroll-right:1");
    let d = settle(&mut shell);
    let landed = strip(&d, "x").unwrap_or_default();
    let expected = (headed - step).max(-max);
    j.guard(
        "a right click while the left glide runs lands one step back from that glide's target",
        centred
            && back
            && both
            && forth
            && (midway - headed).abs() > 0.5
            && (landed - expected).abs() < 0.5,
        json!({
            "midGlide": (midway - headed).abs() > 0.5,
            "landedOnTarget": (landed - expected).abs() < 0.5,
            "stoppedAtLeftTarget": (landed - headed).abs() < 0.5,
        }),
    );
    // Narrowing the window brings the active tab back into the strip.
    let shown = |d: &Value| d["shell"]["tabs"]["strips"][0]["activeShown"] == true;
    shell.resize(1400.0, 620.0);
    // Moving off the last tab and back scrolls it into view.
    let reselected = shell.chord("tab.prev").1 && shell.chord("tab.next").1;
    let wide = settle(&mut shell);
    shell.resize(1180.0, 620.0);
    let narrow = settle(&mut shell);
    j.guard(
        "the active tab, in view at 1400, is in view again at 1180",
        reselected && shown(&wide) && shown(&narrow),
        json!({ "wide": shown(&wide), "narrow": shown(&narrow) }),
    );

    // Back to the four tabs the round-trip guard below expects.
    let shed = (0..8).all(|_| shell.chord("tab.close").1);
    let (shrunk, d) = shell.wait(SETTLE, |d| tab_counts(d) == [4]);
    j.guard(
        "closing them leaves the four tabs the strip started with",
        shed && shrunk,
        json!({ "panes": d["shell"]["tabs"]["panes"] }),
    );
    let (h, _) = press(&mut shell, &mut chords, "view.toggleProjectSidebar");
    let (gone, _) = shell.wait(SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == json!(true) && !painted(d, "projects")
    });
    let hidden = h && gone;
    press(&mut shell, &mut chords, "view.toggleProjectSidebar");
    let (_, d) = shell.wait(SETTLE, |d| painted(d, "projects"));
    j.guard(
        "view.toggleProjectSidebar hides and shows the project panel",
        hidden && painted(&d, "projects"),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "search.open");
    let opened = h && d["shell"]["overlay"]["kind"] == json!("search") && painted(&d, "search");
    shell.key("escape");
    let d = shell.dump();
    j.guard(
        "search.open opens the palette and Escape closes it",
        opened && d["shell"]["overlay"].is_null(),
        json!({}),
    );
    let (h, d) = press(&mut shell, &mut chords, "nav.dashboard");
    let home = h && page(&d) == "home";
    let (h, d) = press(&mut shell, &mut chords, "nav.back");
    j.guard(
        "nav.dashboard goes home and nav.back returns to the workstream",
        home && h && page(&d) == "workstream" && route_ws(&d).as_deref() == Some(ws.as_str()),
        json!({ "route": d["shell"]["route"] }),
    );
    j.guard(
        "the tab tree survived the round trip",
        tab_counts(&d) == [4],
        json!({ "panes": d["shell"]["tabs"]["panes"] }),
    );
    j.note("chords", Value::Object(chords));
    let mut chords_after = serde_json::Map::new();

    j.step("a registered tab kind builds, updates and closes its tabs");
    let built = built_tabs.borrow().len();
    let d = shell.dump();
    let focused = d["shell"]["tabs"]["focused"].as_u64();
    let active = d["shell"]["tabs"]["panes"]
        .as_array()
        .and_then(|p| p.iter().find(|p| p["id"].as_u64() == focused))
        .and_then(|p| p["active"].as_u64())
        .expect("an active tab");
    let place = built_tabs
        .borrow()
        .iter()
        .find(|p| u64::from(p.tab) == active)
        .cloned()
        .expect("the active agent tab was built");
    let update = TabUpdate {
        key: Some("session-g9".into()),
        title: Some("Planning".into()),
        ..Default::default()
    };
    shell.cx.update(|cx| kinds::update(&place, update, cx));
    let d = shell.dump();
    let tabs_before = tab_counts(&d);
    j.guard(
        "the kind built the tabs it was shown, and its write-back renames the tab",
        built > 0 && active_title(&d).as_deref() == Some("Planning"),
        json!({ "active": active_title(&d) }),
    );
    shell.nav(|n, _, cx| n.select_agent_tab(&ws, "session-g9", "Plan", cx));
    let d = shell.dump();
    j.guard(
        "selecting that session focuses the same tab, not a second one",
        tab_counts(&d) == tabs_before && active_title(&d).as_deref() == Some("Planning"),
        json!({ "panes": tab_counts(&d) }),
    );
    let (archived, _) = press(&mut shell, &mut chords_after, "tab.archive");
    let (ended, _) = press(&mut shell, &mut chords_after, "tab.close");
    let last_two: Vec<(String, bool)> = closed_tabs
        .borrow()
        .iter()
        .rev()
        .take(2)
        .rev()
        .cloned()
        .collect();
    j.guard(
        "tab.archive closes it as archived, tab.close as ended",
        archived
            && ended
            && last_two.first() == Some(&("Planning".to_string(), true))
            && last_two.get(1).is_some_and(|(_, a)| !a),
        json!({ "closed": last_two }),
    );

    j.step("search finds the workstream and Enter opens it");
    shell.chord("nav.dashboard");
    let _ = shell.wait(SETTLE, |d| page(d) == "home");
    hyprlayer_desktop::notify::click_workstream(&ws);
    let (notified_open, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && route_ws(d).as_deref() == Some(ws.as_str())
    });
    j.guard(
        "a notification click opens its workstream",
        notified_open,
        json!({ "opened": notified_open }),
    );
    shell.chord("nav.dashboard");
    shell.chord("search.open");
    shell.type_text("GPUI tabs");
    let hit = format!("search:workstream:{ws}");
    let (found, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["hits"]
            .as_array()
            .is_some_and(|h| h.first() == Some(&json!(hit)))
    });
    shell.key("enter");
    let (picked, d2) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && route_ws(d).as_deref() == Some(ws.as_str())
    });
    j.guard(
        "the workstream ranks first, and Enter opens it and closes the palette",
        found && picked && d2["shell"]["overlay"].is_null(),
        json!({ "first": d["shell"]["overlay"]["hits"][0] }),
    );

    j.step("the server popover lists the servers and closes on Escape");
    // An attached server on this machine goes by its profile's generated name.
    let local = hyprlayer_client::hosts::server_name(&sandbox.root.join("proxy"));
    j.alias(&local, "$LOCAL_SERVER");
    shell.click("status");
    let d = shell.dump();
    let open = d["shell"]["status"]["popover"] == json!(true)
        && painted(&d, "status-popover")
        && painted(&d, "server-menu:local");
    shell.key("escape");
    let d = shell.dump();
    j.guard(
        "the bar names the server it is connected to, and Escape closes its popover",
        open && d["shell"]["status"]
            == json!({ "label": format!("connected · {local}"), "tone": "ok", "popover": false }),
        json!({ "status": d["shell"]["status"] }),
    );

    j.step("rename it");
    shell.nav(|n, window, cx| n.rename_workstream(&ws, "GPUI renamed", window, cx));
    let (renamed, d) = shell.wait(SETTLE, |d| {
        label_of(d, &ws).as_deref() == Some("GPUI renamed")
    });
    j.guard(
        "the sidebar shows the new title",
        renamed,
        json!({ "label": label_of(&d, &ws) }),
    );

    j.step("its row names the branch checked out in its worktree");
    let created = views[0].item.branch.clone();
    let line_is = |shell: &mut Shell, text: &str| {
        shell
            .wait(SETTLE, |d| sidebar_line(d, &ws).as_deref() == Some(text))
            .0
    };
    let before = line_is(&mut shell, &created);
    sandbox.git(&worktree, &["switch", "-qc", "e2e/switched"]);
    let switched = line_is(&mut shell, "e2e/switched");
    sandbox.git(&worktree, &["checkout", "-q", "--detach"]);
    let detached = line_is(&mut shell, "detached HEAD");
    sandbox.git(&worktree, &["switch", "-q", &created]);
    let back = line_is(&mut shell, &created);
    j.guard(
        "it follows a switch, a detached HEAD and the way back",
        before && switched && detached && back,
        json!({ "created": before, "switched": switched, "detached": detached, "back": back }),
    );

    j.step("archive it from the sidebar's menu");
    shell.nav(|n, window, cx| n.archive_dialog(&ws, window, cx));
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "archive-confirm"));
    shell.click("archive-confirm");
    let row = format!("workstreams:{ws}");
    let (archived, d) = shell.wait(SETTLE, |d| {
        page(d) == "board"
            && !painted(d, &row)
            && d["shell"]["archived"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(ws)))
    });
    j.guard(
        "the confirm archives it, back to the board, and it leaves the sidebar",
        asked && archived,
        json!({ "route": d["shell"]["route"], "archived": d["shell"]["archived"] }),
    );

    j.step("a list read from before a create keeps the new workstream open");
    let raced = text(
        &io.handle()
            .block_on(create_workstream(&mut j, &client, &project_path, "Raced")),
        "/item/id",
    );
    j.alias(&raced, "$RACED");
    // Its WorkstreamsChanged waits unprocessed, so the settled list still lacks it.
    shell.nav(|n, _, cx| {
        n.go(Route::workstream(&project_path, &raced), cx);
        n.workstreams.update(cx, |_, cx| cx.notify());
    });
    let (kept, d) = shell.wait(SETTLE, |d| {
        route_ws(d).as_deref() == Some(raced.as_str())
            && d["lists"]["workstreams"]
                .as_array()
                .is_some_and(|l| l.iter().any(|r| r["key"].as_str() == Some(raced.as_str())))
    });
    j.guard(
        "the route stays on it until a later read lists it",
        kept,
        json!({ "route": d["shell"]["route"] }),
    );

    j.step("robot colours are handed out in turn per project, kept for life, and pruned only when gone");
    let mut turn_ids = vec![raced.clone()];
    for idx in 1..10 {
        let id = text(
            &io.handle().block_on(create_workstream(
                &mut j,
                &client,
                &project_path,
                &format!("Turn {idx}"),
            )),
            "/item/id",
        );
        turn_ids.push(id);
    }
    let last_turn = turn_ids.last().cloned().unwrap_or_default();
    let (all_ten_listed, _) = shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["key"].as_str() == Some(last_turn.as_str()))
        })
    });
    let ordered_ten: Vec<String> = shell.dump()["lists"]["workstreams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["key"]
                .as_str()
                .is_some_and(|k| turn_ids.iter().any(|id| id == k))
        })
        .filter_map(|r| r["key"].as_str().map(str::to_string))
        .collect();
    let initial_slots: std::collections::BTreeMap<String, u8> =
        shell.nav(|n, _, _| n.state.critter_slots.clone());
    let ten_slots: Vec<u8> = ordered_ten
        .iter()
        .filter_map(|id| initial_slots.get(id).copied())
        .collect();
    let distinct_in_ten: std::collections::BTreeSet<u8> = ten_slots.iter().copied().collect();
    let no_adjacent_match = ten_slots.windows(2).all(|w| w[0] != w[1]);
    let rendered_hues: Vec<String> = shell.nav(|n, _, cx| {
        let sidebar = n.sidebar.read(cx);
        ordered_ten
            .iter()
            .filter_map(|id| sidebar.rendered_hue(id).map(str::to_string))
            .collect()
    });
    let expected_hues: Vec<String> = shell.cx.read(|cx| {
        let critters = hyprlayer_ui::theme::tokens(cx).critters;
        ten_slots
            .iter()
            .map(|&slot| hyprlayer_ui::theme::rgb_hex(critters.pick(usize::from(slot))))
            .collect()
    });
    let rendered_matches_slots =
        rendered_hues.len() == ten_slots.len() && rendered_hues == expected_hues;
    let rendered_no_adjacent_match = rendered_hues.windows(2).all(|w| w[0] != w[1]);

    let repo_two = sandbox.fixture_repo("demo-two", &[("README.md", "# demo two\n")]);
    let project_two = io
        .handle()
        .block_on(client.import_project(
            repo_two.display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ))
        .expect("import second project")
        .path;
    let p2_ws = text(
        &io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project_two,
            "Second project first",
        )),
        "/item/id",
    );
    let (p2_listed, _) = shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["key"].as_str() == Some(p2_ws.as_str()))
        })
    });
    let p2_slot = shell.nav(|n, _, _| n.state.critter_slots.get(&p2_ws).copied());

    let rename_id = turn_ids[1].clone();
    let pin_id = turn_ids[2].clone();
    let restore_id = turn_ids[3].clone();
    let purge_id = turn_ids[4].clone();
    let failed_arch_id = turn_ids[5].clone();
    let _ = io
        .handle()
        .block_on(client.rename_workstream(rename_id.clone(), "Turn 1 renamed".into()));
    shell.nav(|n, _, cx| n.toggle_pin(&pin_id, cx));

    let failed_arch_slug = shell
        .nav(|n, _, cx| {
            n.workstreams
                .read(cx)
                .current(cx)
                .and_then(|all| all.iter().find(|w| w.item.id == failed_arch_id))
                .map(|w| w.item.slug.clone())
        })
        .expect("failed_arch_id workstream slug");
    shell.link().replace_text(
        &format!("{failed_arch_slug}\",\"archive_exists\""),
        &format!("{failed_arch_slug}\",\"_archive_exists\""),
    );
    let mut shell = shell.reopen(&io, &sandbox);
    let _ = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && d["lists"]["workstreams"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["key"].as_str() == Some(failed_arch_id.as_str()))
            })
    });
    let seed_deadline = std::time::Instant::now() + SETTLE;
    while !shell.nav(|n, _, cx| {
        let q = n.archived.read(cx);
        q.settled() && q.error().is_none() && q.current(cx).is_some()
    }) && std::time::Instant::now() < seed_deadline
    {
        shell.wait(Duration::from_millis(100), |_| false);
    }
    let arch_seeded = shell.nav(|n, _, cx| {
        let q = n.archived.read(cx);
        q.settled() && q.error().is_none() && q.current(cx).is_some()
    });
    let _ = io
        .handle()
        .block_on(client.archive_workstream(failed_arch_id.clone(), true));
    let (failed_arch_settled, _) = shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            !rows
                .iter()
                .any(|r| r["key"].as_str() == Some(failed_arch_id.as_str()))
        })
    });
    let fail_deadline = std::time::Instant::now() + SETTLE;
    while !shell.nav(|n, _, cx| {
        let q = n.archived.read(cx);
        q.settled() && q.error().is_some()
    }) && std::time::Instant::now() < fail_deadline
    {
        shell.wait(Duration::from_millis(100), |_| false);
    }
    let arch_read_failed = shell.nav(|n, _, cx| {
        let q = n.archived.read(cx);
        q.settled() && q.error().is_some() && q.current(cx).is_some()
    });
    let slot_kept_on_archived_error = shell
        .nav(|n, _, _| n.state.critter_slots.get(&failed_arch_id).copied())
        == initial_slots.get(&failed_arch_id).copied();
    shell.link().clear_replace_text();
    let _ = io
        .handle()
        .block_on(client.restore_workstream(failed_arch_id.clone(), None));
    let mut shell = shell.reopen(&io, &sandbox);
    let _ = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && d["lists"]["workstreams"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["key"].as_str() == Some(failed_arch_id.as_str()))
            })
    });

    let _ = io
        .handle()
        .block_on(client.archive_workstream(restore_id.clone(), true));
    let _ = io
        .handle()
        .block_on(client.archive_workstream(purge_id.clone(), true));
    let (both_archived, _) = shell.wait(SETTLE, |d| {
        d["shell"]["archived"]
            .as_array()
            .is_some_and(|a| a.contains(&json!(restore_id)) && a.contains(&json!(purge_id)))
    });
    let slot_kept_while_archived = shell
        .nav(|n, _, _| n.state.critter_slots.get(&restore_id).copied())
        == initial_slots.get(&restore_id).copied();
    let _ = io
        .handle()
        .block_on(client.restore_workstream(restore_id.clone(), None));
    let _ = io
        .handle()
        .block_on(client.delete_archived_workstream(purge_id.clone()));
    let (restored_and_purged, _) = shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["key"].as_str() == Some(restore_id.as_str()))
        }) && d["shell"]["archived"]
            .as_array()
            .is_some_and(|a| !a.contains(&json!(purge_id)))
    });
    let after_ops: std::collections::BTreeMap<String, u8> =
        shell.nav(|n, _, _| n.state.critter_slots.clone());
    let stable_across_ops = turn_ids
        .iter()
        .filter(|id| **id != purge_id)
        .all(|id| after_ops.get(id) == initial_slots.get(id));
    let purged_dropped = !after_ops.contains_key(&purge_id);

    let state_path = sandbox.root.join("desktop/config/native-client-state.json");
    let raw_saved = std::fs::read_to_string(&state_path).unwrap_or_default();
    let mut parsed_state: Value = serde_json::from_str(&raw_saved).expect("read state file");
    for host in parsed_state["hosts"]
        .as_object_mut()
        .into_iter()
        .flat_map(|h| h.values_mut())
    {
        if let Some(slots) = host["critter_slots"].as_object_mut() {
            slots.insert(p2_ws.clone(), json!(42));
            slots.insert("offline-kept-ws".into(), json!(5));
        }
    }
    std::fs::write(
        &state_path,
        serde_json::to_string(&parsed_state).expect("encode state"),
    )
    .expect("write state with out-of-range and offline slots");
    shell.link().cut(true);
    let mut offline_shell = shell.reopen(&io, &sandbox);
    let _ = offline_shell.dump();
    let offline_preserved = offline_shell.nav(|n, _, _| {
        n.state.critter_slots.get("offline-kept-ws") == Some(&5)
            && n.state.critter_slots.get(&p2_ws) == Some(&42)
            && n.state.critter_slots.get(&restore_id) == initial_slots.get(&restore_id)
    });
    offline_shell.link().cut(false);
    let (reconnected, _) = offline_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && d["lists"]["workstreams"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["key"].as_str() == Some(restore_id.as_str()))
            })
            && !d["shell"]["archived"].is_null()
    });
    let deadline = std::time::Instant::now() + SETTLE;
    while offline_shell.nav(|n, _, _| n.state.critter_slots.contains_key("offline-kept-ws"))
        && std::time::Instant::now() < deadline
    {
        offline_shell.wait(Duration::from_millis(100), |_| false);
    }
    let reconnected_state: std::collections::BTreeMap<String, u8> =
        offline_shell.nav(|n, _, _| n.state.critter_slots.clone());
    let online_pruned_fake = !reconnected_state.contains_key("offline-kept-ws");
    let out_of_range_kept_and_wraps = reconnected_state.get(&p2_ws) == Some(&42)
        && hyprlayer_ui::theme::Tokens::volt_dark().critters.pick(42)
            == hyprlayer_ui::theme::Tokens::volt_dark()
                .critters
                .pick(42 % 8);
    let survived_restart = turn_ids
        .iter()
        .filter(|id| **id != purge_id)
        .all(|id| reconnected_state.get(id) == initial_slots.get(id));

    for host in parsed_state["hosts"]
        .as_object_mut()
        .into_iter()
        .flat_map(|h| h.values_mut())
    {
        if let Some(obj) = host.as_object_mut() {
            obj.remove("critter_slots");
        }
    }
    std::fs::write(
        &state_path,
        serde_json::to_string(&parsed_state).expect("encode older state"),
    )
    .expect("write older state without critter_slots");
    let mut legacy_shell = offline_shell.reopen(&io, &sandbox);
    let (legacy_loaded, _) = legacy_shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["key"].as_str() == Some(restore_id.as_str()))
        })
    });
    let legacy_slots: std::collections::BTreeMap<String, u8> =
        legacy_shell.nav(|n, _, _| n.state.critter_slots.clone());
    let legacy_assigned = turn_ids
        .iter()
        .filter(|id| **id != purge_id)
        .all(|id| legacy_slots.contains_key(id));
    j.guard(
        "ten workstreams take all eight slots without adjacent matches, second project starts at 0, slots survive rename/pin/archive-restore/failed-archived-read/restart/offline, and gone workstreams prune once settled",
        all_ten_listed
            && ten_slots.len() == 10
            && distinct_in_ten.len() == 8
            && no_adjacent_match
            && rendered_matches_slots
            && rendered_no_adjacent_match
            && p2_listed
            && p2_slot == Some(0)
            && arch_seeded
            && failed_arch_settled
            && arch_read_failed
            && slot_kept_on_archived_error
            && both_archived
            && slot_kept_while_archived
            && restored_and_purged
            && stable_across_ops
            && purged_dropped
            && offline_preserved
            && reconnected
            && online_pruned_fake
            && out_of_range_kept_and_wraps
            && survived_restart
            && legacy_loaded
            && legacy_assigned,
        json!({
            "tenCount": ten_slots.len(),
            "distinctInTen": distinct_in_ten.len(),
            "noAdjacentMatch": no_adjacent_match,
            "renderedMatchesSlots": rendered_matches_slots,
            "renderedNoAdjacentMatch": rendered_no_adjacent_match,
            "secondProjectSlot": p2_slot,
            "archReadFailed": arch_read_failed,
            "slotKeptOnArchivedError": slot_kept_on_archived_error,
            "slotKeptWhileArchived": slot_kept_while_archived,
            "stableAcrossOps": stable_across_ops,
            "purgedDropped": purged_dropped,
            "offlinePreserved": offline_preserved,
            "onlinePrunedFake": online_pruned_fake,
            "outOfRangeWraps": out_of_range_kept_and_wraps,
            "survivedRestart": survived_restart,
            "legacyAssigned": legacy_assigned,
        }),
    );

    legacy_shell.quit();
    drop(server);
    j.finish();
}

/// The keys the one host entry of `native-client-state.json` holds, sorted.
fn saved_width(sandbox: &Sandbox, key: &str) -> Option<f64> {
    let file = sandbox.root.join("desktop/config/native-client-state.json");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
    state["hosts"]
        .as_object()?
        .values()
        .find_map(|host| host[key].as_f64())
}

fn saved_host_state(sandbox: &Sandbox) -> Vec<String> {
    let file = sandbox.root.join("desktop/config/native-client-state.json");
    let raw = std::fs::read_to_string(file).unwrap_or_default();
    let state: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let mut keys: Vec<String> = state["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|hosts| hosts.values())
        .flat_map(|host| host.as_object().into_iter().flat_map(|h| h.keys()))
        .map(String::clone)
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Sends a command's default chord, recording what was sent.
fn press(
    shell: &mut Shell,
    chords: &mut serde_json::Map<String, Value>,
    id: &str,
) -> (bool, Value) {
    let (keystroke, handled) = shell.chord(id);
    chords.insert(
        id.into(),
        json!({ "keystroke": keystroke, "handled": handled }),
    );
    (handled, shell.dump())
}

#[derive(Default)]
struct Probe {
    opened: Rc<RefCell<Vec<TabPlace>>>,
    closed: Rc<RefCell<Vec<(String, bool)>>>,
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl TabKind for Probe {
    fn open(&self, place: &TabPlace, _: &mut Window, cx: &mut App) -> AnyView {
        self.opened.borrow_mut().push(place.clone());
        cx.new(|_| Blank).into()
    }

    fn close(&self, place: &TabPlace, _: Option<&AnyView>, archived: bool, _: &mut App) {
        self.closed
            .borrow_mut()
            .push((place.spec.title.clone(), archived));
    }
}

fn label_of(dump: &Value, ws: &str) -> Option<String> {
    dump["lists"]["workstreams"]
        .as_array()?
        .iter()
        .find(|r| r["key"].as_str() == Some(ws))?["label"]
        .as_str()
        .map(str::to_string)
}
