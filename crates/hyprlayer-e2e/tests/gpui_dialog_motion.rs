//! Dialogs open in place, as Discover's does: the Archive and Project settings boxes paint at their
//! settled position on the first frame, not dropping from the window top, and draw nothing once
//! settled. Needs `--features gpui`.

use std::time::{Duration, Instant};

use gpui::{Bounds, Pixels};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, json, text};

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

    shell.quit();
    j.finish();
}
