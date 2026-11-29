//! `workstream_lifecycle` and `workstream_mutations` through the GPUI shell: create from the
//! dialog, drive every tab and pane chord, rename, cycle the stage, and archive from the
//! header, asserting the sidebar, the board and the tab tree the user sees. Needs `--features gpui`.
#![cfg(unix)]

use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{active_title, page, painted, panes, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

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
    let mut j = Journey::new("gpui_workstreams", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);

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
        clicked && page(&dump) == "board" && painted(&dump, "board-new"),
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
    j.note("ws.new", json!(keystroke));
    j.guard("the chord opens the dialog", handled && open, json!({}));
    shell.type_text("GPUI tabs");
    shell.click("create-submit");
    let (created, dump) = shell.wait(SETTLE, |d| page(d) == "workstream" && route_ws(d).is_some());
    let ws = route_ws(&dump).unwrap_or_default();
    j.alias(&ws, "$WS");
    j.guard(
        "the workstream opens with one Agent tab",
        created && panes(&dump) == vec![(1, vec!["Agent".to_string()], Some(1))],
        json!({ "panes": dump["shell"]["tabs"]["panes"] }),
    );
    let row = format!("workstreams:{ws}");
    let (listed, dump) = shell.wait(SETTLE, |d| painted(d, &row));
    j.guard("its sidebar row is painted", listed, json!({ "row": row }));
    j.guard(
        "the header names it",
        painted(&dump, "workstream-title") && painted(&dump, "workstream-archive"),
        json!({}),
    );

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
    let (h, d) = press(&mut shell, &mut chords, "view.toggleProjectSidebar");
    let hidden = h && d["shell"]["sidebarCollapsed"] == json!(true) && !painted(&d, "projects");
    let (_, d) = press(&mut shell, &mut chords, "view.toggleProjectSidebar");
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

    j.step("shift-tab cycles a fresh agent tab's stage");
    // Three quick presses settle as one write of the third stage.
    let pressed = (0..3).all(|_| shell.chord("ws.cycleStage").1);
    let (cycled, d) = shell.wait(SETTLE, |d| stage_of(d, &ws) == Some("implement".into()));
    j.guard(
        "general steps through research and plan to implement on the server",
        pressed && cycled,
        json!({ "stage": stage_of(&d, &ws) }),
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

    j.step("archive it from the header");
    shell.click("workstream-archive");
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

    shell.quit();
    drop(server);
    j.finish();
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

fn stage_of(dump: &Value, ws: &str) -> Option<String> {
    let shown = &dump["shell"]["workstream"];
    (shown["id"].as_str() == Some(ws)).then(|| shown["stage"].as_str().map(str::to_string))?
}

fn label_of(dump: &Value, ws: &str) -> Option<String> {
    dump["lists"]["workstreams"]
        .as_array()?
        .iter()
        .find(|r| r["key"].as_str() == Some(ws))?["label"]
        .as_str()
        .map(str::to_string)
}
