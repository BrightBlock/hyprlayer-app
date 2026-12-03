//! Open in (`OpenInMenu`) in the GPUI title bar, on a fixed app list and the effects recorder: no
//! project shows no trigger; the board's trigger shows the default app and the project path; the
//! menu lists the default first, the rest in order, then Copy path, numbered; a click, a digit
//! and Copy path each record one effect and close it; a workstream opens its worktree; a failed
//! open still closes; a local server's list comes from detection. Needs `--features gpui`.

use std::time::Duration;

use gpui::ClipboardItem;
use hyprlayer_client::editors::{EditorKind, EditorTarget};
use hyprlayer_desktop::config::{Config, Editors};
use hyprlayer_desktop::effects;
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const TRIGGER: &str = "open-in";
const PANEL: &str = "open-in:panel";
/// A 1x1 PNG, as `editors::icon_data_url` writes an app's icon.
const ICON: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn target(id: &str, name: &str, kind: EditorKind, open_with: Option<&str>) -> EditorTarget {
    EditorTarget {
        id: id.into(),
        name: name.into(),
        kind,
        open_with: open_with.map(str::to_string),
        icon_data_url: (id == "cursor").then(|| ICON.to_string()),
    }
}

/// `detect`'s order: Finder first. Terminal before the editors shows the default moving up.
fn targets() -> Vec<EditorTarget> {
    vec![
        target("files", "Finder", EditorKind::Files, None),
        target(
            "terminal",
            "Terminal",
            EditorKind::Terminal,
            Some("Terminal"),
        ),
        target("cursor", "Cursor", EditorKind::Editor, Some("Cursor")),
        target("zed", "Zed", EditorKind::Editor, Some("Zed")),
    ]
}

fn oi(d: &Value) -> &Value {
    &d["shell"]["openIn"]
}

fn page(d: &Value) -> &str {
    d["shell"]["route"]["page"].as_str().unwrap_or_default()
}

fn open(d: &Value) -> bool {
    oi(d)["open"] == json!(true) && painted(d, PANEL)
}

fn closed(d: &Value) -> bool {
    oi(d)["open"] == json!(false) && painted(d, TRIGGER) && !painted(d, PANEL)
}

fn effects_of(d: &Value) -> Vec<Value> {
    d["effects"].as_array().cloned().unwrap_or_default()
}

fn items(d: &Value) -> Vec<Value> {
    oi(d)["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| json!([i["key"], i["number"], i["icon"]]))
        .collect()
}

fn face(d: &Value) -> Value {
    json!({
        "shown": oi(d)["shown"],
        "dir": oi(d)["dir"],
        "title": oi(d)["title"],
        "default": oi(d)["default"],
        "face": oi(d)["face"],
    })
}

fn open_menu(shell: &mut Shell) -> (bool, Value) {
    shell.click(TRIGGER);
    shell.wait(PAINT, open)
}

fn sidebar(d: &Value) -> Option<bool> {
    d["shell"]["sidebarCollapsed"].as_bool()
}

/// Opens the menu, which takes focus, presses the chord, and closes it again if still open.
fn chord_while_open(shell: &mut Shell, id: &str, done: impl Fn(&Value) -> bool) -> bool {
    let (shown, _) = open_menu(shell);
    shell.chord(id);
    let (ran, _) = shell.wait(PAINT, done);
    if oi(&shell.dump())["open"] == json!(true) {
        shell.key("escape");
        shell.wait(PAINT, |d| oi(d)["open"] == json!(false));
    }
    shown && ran
}

/// Each tab's composer text on the shown workstream.
fn composer_texts(d: &Value) -> Vec<String> {
    d["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|pane| pane["tabs"].as_array().into_iter().flatten())
        .filter_map(|tab| tab["view"]["composer"]["text"].as_str().map(str::to_string))
        .collect()
}

/// Focuses the shown workstream's active tab's composer; whether it had one.
fn focus_composer(shell: &mut Shell) -> bool {
    shell.nav(|n, window, cx| {
        let Some((ws, tab)) = n
            .current_tabs()
            .and_then(|(ws, tabs)| Some((ws.to_string(), tabs.active_tab()?.clone())))
        else {
            return false;
        };
        let view = n.tab_view(&ws, &tab, window, cx);
        SessionTab::of(&view)
            .and_then(|t| t.read(cx).composer(cx))
            .map(|c| c.update(cx, |c, cx| c.focus(window, cx)))
            .is_some()
    })
}

/// The newest effect once there are `n`, and whether the menu closed by then.
fn ran(shell: &mut Shell, n: usize) -> (bool, Value) {
    let (done, d) = shell.wait(PAINT, |d| effects_of(d).len() == n && closed(d));
    (done, effects_of(&d).last().cloned().unwrap_or(Value::Null))
}

fn clipboard(shell: &mut Shell) -> Option<String> {
    shell.cx.read_from_clipboard().and_then(|item| item.text())
}

#[test]
fn gpui_open_in() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_open_in", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", |c| Config {
        editors: Editors::Fixed(targets()),
        ..c
    });

    j.step("with no project shown there is no trigger");
    let (home, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && page(d) == "home"
            && painted(d, "quick-settings")
            && oi(d)["shown"] == json!(false)
    });
    j.guard(
        "Home shows the gear but no Open trigger",
        home && !painted(&d, TRIGGER) && oi(&d)["dir"].is_null(),
        json!({ "page": page(&d), "trigger": painted(&d, TRIGGER), "openIn": face(&d) }),
    );

    j.step("the board's trigger shows the default app and the project path");
    shell.click(&format!("projects:{project}"));
    let (board, d) = shell.wait(SETTLE, |d| page(d) == "board" && closed(d));
    j.guard(
        "the first editor is the default, drawn from its icon, and the menu would open the project",
        board
            && oi(&d)["dir"] == json!(project)
            && oi(&d)["title"] == json!("Open demo in…")
            && oi(&d)["default"] == json!("cursor")
            && oi(&d)["face"] == json!("image"),
        face(&d),
    );
    let (trigger, gear) = (shell.bounds_of(TRIGGER), shell.bounds_of("quick-settings"));
    // Tracked bounds are padding boxes: the trigger's and the panel's 1pt borders sit outside.
    let outer = |b: gpui::Bounds<gpui::Pixels>| b.dilate(gpui::px(1.0));
    j.guard(
        "it sits just before the gear, 26 tall",
        trigger.zip(gear).is_some_and(|(t, g)| {
            f32::from(outer(t).size.height) == 26.0 && f32::from(g.left() - outer(t).right()) == 8.0
        }),
        json!({
            "height": trigger.map(|t| f32::from(outer(t).size.height)),
            "gap": trigger.zip(gear).map(|(t, g)| f32::from(g.left() - outer(t).right())),
        }),
    );

    j.step("opening lists the default, the rest in order, then Copy path, numbered");
    let (shown, d) = open_menu(&mut shell);
    let keys = ["cursor", "files", "terminal", "zed", "copy-path"];
    j.guard(
        "five rows under the header, each with its icon and number",
        shown
            && painted(&d, "open-in:header")
            && keys
                .iter()
                .all(|k| painted(&d, &format!("open-in:item:{k}")))
            && items(&d)
                == vec![
                    json!(["cursor", 1, "image"]),
                    json!(["files", 2, "folder"]),
                    json!(["terminal", 3, "terminal"]),
                    json!(["zed", 4, "code"]),
                    json!(["copy-path", 5, "copy"]),
                ],
        json!({ "items": oi(&d)["items"], "header": painted(&d, "open-in:header") }),
    );
    let (trigger, panel) = (shell.bounds_of(TRIGGER), shell.bounds_of(PANEL));
    // The width follows the platform's text metrics, so only its range is pinned.
    let placed = trigger.zip(panel).map(|(t, p)| {
        let (t, p) = (outer(t), outer(p));
        json!({
            "right": f32::from(p.right() - t.right()),
            "below": f32::from(p.top() - t.bottom()),
            "widthInRange": (240.0..=320.0).contains(&f32::from(p.size.width)),
        })
    });
    j.guard(
        "the menu hangs end-aligned 4 under the trigger, 240 to 320 wide",
        placed.as_ref().is_some_and(|p| {
            p["right"] == json!(0.0) && p["below"] == json!(4.0) && p["widthInRange"] == json!(true)
        }),
        json!({ "placed": placed }),
    );

    j.step("a click runs its app and closes the menu");
    shell.click("open-in:item:cursor");
    let (done, last) = ran(&mut shell, 1);
    j.guard(
        "Cursor records an open of the project with its app",
        done && last == json!({ "op": "openPath", "path": project, "app": "Cursor" }),
        json!({ "effect": last }),
    );

    j.step("a number key runs its row while the menu is open");
    open_menu(&mut shell);
    let pressed = shell.key("2");
    let (done, last) = ran(&mut shell, 2);
    j.guard(
        "2 runs Finder, the system's own open, and closes the menu",
        pressed && done && last == json!({ "op": "openPath", "path": project, "app": null }),
        json!({ "handled": pressed, "effect": last }),
    );
    shell.key("3");
    let d = shell.dump();
    j.guard(
        "closed, a number key does nothing",
        closed(&d) && effects_of(&d).len() == 2,
        json!({ "open": oi(&d)["open"], "effects": effects_of(&d).len() }),
    );
    open_menu(&mut shell);
    shell.key("6");
    let d = shell.dump();
    j.guard(
        "open, a number past the last row does nothing and leaves it open",
        open(&d) && effects_of(&d).len() == 2,
        json!({ "open": oi(&d)["open"], "effects": effects_of(&d).len() }),
    );

    j.step("Copy path records the path and leaves the clipboard alone");
    shell
        .cx
        .write_to_clipboard(ClipboardItem::new_string("before".into()));
    shell.click("open-in:item:copy-path");
    let (done, last) = ran(&mut shell, 3);
    let held = clipboard(&mut shell);
    j.guard(
        "the recorder holds a copy of the project path and the clipboard is unchanged",
        done && last == json!({ "op": "copy", "text": project })
            && held.as_deref() == Some("before"),
        json!({ "effect": last, "clipboard": held }),
    );

    j.step("Escape, the trigger and a press outside each close it");
    open_menu(&mut shell);
    let escaped = shell.key("escape");
    let (gone, _) = shell.wait(PAINT, closed);
    open_menu(&mut shell);
    shell.click(TRIGGER);
    let (toggled, _) = shell.wait(PAINT, closed);
    open_menu(&mut shell);
    // The status bar's server item sits under the backdrop, which takes the press.
    shell.click("status");
    let (outside, d) = shell.wait(PAINT, closed);
    j.guard(
        "each closes it without running anything",
        escaped
            && gone
            && toggled
            && outside
            && !painted(&d, "status-popover")
            && effects_of(&d).len() == 3,
        json!({ "escape": gone, "trigger": toggled, "outside": outside, "effects": effects_of(&d).len() }),
    );

    j.step("app chords run while the menu holds focus, and its digits keep to bare keys");
    let before = sidebar(&shell.dump());
    let sidebar_ran = chord_while_open(&mut shell, "view.toggleProjectSidebar", |d| {
        sidebar(d) != before
    });
    let sidebar_back = chord_while_open(&mut shell, "view.toggleProjectSidebar", |d| {
        sidebar(d) == before
    });
    let home = chord_while_open(&mut shell, "nav.dashboard", |d| page(d) == "home");
    let ran_nothing = effects_of(&shell.dump()).len() == 3;
    shell.click(&format!("projects:{project}"));
    let (board, _) = shell.wait(SETTLE, |d| page(d) == "board" && closed(d));
    j.guard(
        "the sidebar and Dashboard chords each run with the menu open, and run no row",
        sidebar_ran && sidebar_back && home && ran_nothing && board,
        json!({ "sidebar": sidebar_ran && sidebar_back, "dashboard": home, "ranNothing": ran_nothing }),
    );

    j.step("a workstream's page opens its worktree");
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Open me"));
    let (id, worktree) = (text(&view, "/item/id"), text(&view, "/item/worktreePath"));
    shell.wait(SETTLE, |d| painted(d, &format!("card:{id}")));
    shell.click(&format!("card:{id}"));
    let (there, d) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && oi(d)["dir"] == json!(worktree) && closed(d)
    });
    let name = worktree
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "the trigger names the worktree",
        there && oi(&d)["title"] == json!(format!("Open {name} in…")),
        face(&d),
    );
    open_menu(&mut shell);
    shell.key("1");
    let (done, last) = ran(&mut shell, 4);
    j.guard(
        "1 opens the worktree in Cursor",
        done && last == json!({ "op": "openPath", "path": worktree, "app": "Cursor" }),
        json!({ "effect": last }),
    );

    j.step("a failed open still closes the menu");
    shell.cx.update(|cx| effects::fail_opens(true, cx));
    open_menu(&mut shell);
    shell.click("open-in:item:zed");
    let (done, last) = ran(&mut shell, 5);
    let d = shell.dump();
    j.guard(
        "the open is attempted, the menu closes and the failure is logged",
        done && last == json!({ "op": "openPath", "path": worktree, "app": "Zed" })
            && oi(&d)["failed"] == json!("opening in Zed failed: the recorder failed this open"),
        json!({ "effect": last, "failed": oi(&d)["failed"] }),
    );
    shell.cx.update(|cx| effects::fail_opens(false, cx));
    let (again, _) = open_menu(&mut shell);
    shell.key("escape");
    let (shut, _) = shell.wait(PAINT, closed);
    j.guard(
        "the menu opens and closes again afterwards",
        again && shut,
        json!({ "opened": again, "closed": shut }),
    );

    j.step("number keys run rows whatever has focus, as on a fresh workstream's first visit");
    let fresh = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Fresh"));
    let (fresh_id, fresh_dir) = (text(&fresh, "/item/id"), text(&fresh, "/item/worktreePath"));
    let row = format!("workstreams:{fresh_id}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (visited, _) = shell.wait(SETTLE, |d| {
        oi(d)["dir"] == json!(fresh_dir) && !composer_texts(d).is_empty()
    });
    let (opened, _) = open_menu(&mut shell);
    // Live, the new tab's deferred focus lands after the menu opens (a covered window's first
    // frame of it); here the composer is handed focus directly.
    let focused = focus_composer(&mut shell);
    shell.key("1");
    let (done, last) = ran(&mut shell, 6);
    let typed = composer_texts(&shell.dump());
    j.guard(
        "1 opens the worktree in Cursor and types nothing into the composer",
        visited
            && opened
            && focused
            && done
            && last == json!({ "op": "openPath", "path": fresh_dir, "app": "Cursor" })
            && typed.iter().all(String::is_empty),
        json!({ "focused": focused, "effect": last, "composers": typed }),
    );

    j.step("after a chord lands on a page whose tab takes focus, Escape still closes the menu");
    shell.click(&format!("projects:{project}"));
    let (board, _) = shell.wait(SETTLE, |d| page(d) == "board" && closed(d));
    let (shown, _) = open_menu(&mut shell);
    shell.chord("nav.back");
    let (back, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && oi(d)["dir"] == json!(fresh_dir)
    });
    let held = oi(&shell.dump())["open"] == json!(true);
    shell.key("escape");
    let (gone, _) = shell.wait(PAINT, closed);
    j.guard(
        "Back runs with the menu open, the menu stays, and Escape closes it",
        board && shown && back && held && gone,
        json!({ "back": back, "held": held, "closed": gone }),
    );

    // The host's own apps vary, so this checks only what `detect` always lists.
    j.step("on a local server the apps come from detection");
    shell.quit();
    let mut detected = Shell::open_as(&io, &sandbox, "detect", |c| Config {
        editors: Editors::Detect,
        ..c
    });
    let listed = |d: &Value| {
        let keys: Vec<Value> = items(d).iter().map(|i| i[0].clone()).collect();
        (
            keys.contains(&json!("files")),
            keys.last() == Some(&json!("copy-path")),
        )
    };
    let (found, d) = detected.wait(SETTLE, |d| listed(d) == (true, true));
    j.guard(
        "the list holds the file manager and ends in Copy path",
        found,
        json!({ "files": listed(&d).0, "copyPathLast": listed(&d).1 }),
    );

    detected.quit();
    drop(server);
    j.finish();
}
