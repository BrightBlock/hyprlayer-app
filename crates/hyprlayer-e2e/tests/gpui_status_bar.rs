//! The status bar at every width the page can leave it: a long branch, its diff counts and a
//! chat tab's session controls never overlap each other or the server side, whatever the window,
//! the zoom or the docked aside. The branch truncates first; then the counts, the context meter
//! and the effort go, in that order. Against `goal_stub`'s claude. Needs `--features gpui`.
#![cfg(unix)] // windows: goal_claude's hold is a Unix stub's

use std::time::Duration;

use gpui::{Bounds, Pixels};
use hyprlayer_core::{Harness, Stage, WorktreeMode};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::state::AsideWidth;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const BRANCH: &str =
    "e2e/a-very-long-branch-name-that-cannot-fit-beside-the-session-controls-in-the-status-bar";
/// Left to right, as the bar lays them out.
const ITEMS: [&str; 8] = [
    "status-branch",
    "status-diff",
    "status:ctx",
    "status:permission",
    "status:model",
    "status:effort",
    "scripts-button",
    "status-sync",
];
/// The narrowest the branch may get: its icon and a few letters.
const BRANCH_MIN: f32 = 40.0;
/// The bar's side padding.
const PAD: f32 = 12.0;
const SLACK: f32 = 0.5;

/// A window in device px, zoom steps (each ×1.2), and the aside's drag.
struct Case {
    window: f32,
    zoom: u8,
    aside: f32,
}

const CASES: [Case; 8] = [
    Case {
        window: 1400.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 1400.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 1100.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 900.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 700.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 520.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 1320.0,
        zoom: 1,
        aside: 700.0,
    },
    Case {
        window: 1080.0,
        zoom: 1,
        aside: 700.0,
    },
];

fn left(b: Bounds<Pixels>) -> f32 {
    f32::from(b.left())
}

fn right(b: Bounds<Pixels>) -> f32 {
    f32::from(b.right())
}

#[test]
fn gpui_status_bar() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_status_bar", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["branch", BRANCH]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(j.call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Long branch".to_string(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: Some(BRANCH.to_string()),
                branch_prefix: None,
            },
        ))
        .expect("create_workstream");
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");
    goal_stub::control(&sandbox, "usage", "180000 200000");
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_FIRST".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    let sid = session.id;
    j.alias(&sid, "$SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: sid.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    j.step("the session's tab shows the branch, the diff and the session controls in the bar");
    let shown = shell.open_session(&ws, &sid, SETTLE);
    let (all, _) = shell.wait(SETTLE, |d| ITEMS.iter().all(|id| painted(d, id)));
    j.guard(
        "at a roomy width every item of the bar paints",
        shown && all,
        json!({ "shown": shown, "painted": all }),
    );

    for case in CASES {
        j.step(&format!(
            "a {}px window at zoom step {} with the aside dragged to {}px",
            case.window, case.zoom, case.aside
        ));
        shell.resize(case.window, 860.0);
        // Set, not chorded: the session's composer holds the keyboard.
        shell.nav(|n, _, cx| {
            n.state.aside_width = AsideWidth::new(case.aside);
            n.set_appearance(|a| a.zoom = case.zoom, cx);
            cx.notify();
        });
        let (zoomed, _) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(case.zoom));
        shell.next_frames(1);
        let bar = shell.bounds_of("status-bar");
        let found: Vec<_> = ITEMS
            .iter()
            .filter_map(|id| shell.bounds_of(id).map(|b| (*id, b)))
            .collect();
        let shown: Vec<&str> = found.iter().map(|(id, _)| *id).collect();
        // The tracker clips to the window, so a row that ran off it shows as one that reaches the
        // bar's edge: everything must end inside the bar's right padding.
        let inside = bar.is_some_and(|bar| {
            found.iter().all(|(_, b)| {
                left(*b) >= left(bar) + PAD - SLACK && right(*b) <= right(bar) - PAD + SLACK
            })
        });
        let branch = found
            .iter()
            .find(|(id, _)| *id == "status-branch")
            .is_some_and(|(_, b)| f32::from(b.size.width) >= BRANCH_MIN);
        // Every pair, in bar order: an item may spill past more than its neighbour.
        let overlaps: Vec<Value> = found
            .iter()
            .enumerate()
            .flat_map(|(i, a)| found[i + 1..].iter().map(move |b| (a, b)))
            .filter(|(a, b)| right(a.1) > left(b.1) + SLACK)
            .map(|(a, b)| json!([a.0, b.0]))
            .collect();
        j.guard(
            "at the zoom asked for, the bar's items sit side by side inside it, the branch keeps \
             room to read, and the server side always shows",
            zoomed && overlaps.is_empty() && inside && branch && shown.contains(&"status-sync"),
            json!({
                "zoomed": zoomed,
                "shown": shown,
                "overlaps": overlaps,
                "inside": inside,
                "branchReadable": branch,
            }),
        );
    }

    shell.quit();
    drop(server);
    j.finish();
}
