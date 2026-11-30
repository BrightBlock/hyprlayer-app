//! An idle GPUI window on a project page draws no frames and keeps its bounds, and a drive
//! bridge read of a window that draws no frames on its own (covered, or visible behind a Wayland
//! lock screen) repaints it once without resizing it: a one-pixel `resize` to force
//! a frame made the user's window oscillate. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(2);

fn renders(dump: &Value) -> u64 {
    dump["renders"].as_u64().unwrap_or(0)
}

#[test]
fn gpui_idle() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_idle", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Idle"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    let mut shell = Shell::open(&io, &sandbox);

    j.step("the project page settles");
    let row = format!("projects:{project}");
    let (ready, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let card = format!("workstreams:{ws}");
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, &card));
    j.guard(
        "its workstream is painted",
        ready && shown,
        json!({ "card": "workstreams:$WS" }),
    );

    j.step("the window sits idle");
    // A read the click set off, such as a second bootstrap fetch, can still land.
    let mut last = renders(&shell.dump());
    for _ in 0..10 {
        let (_, d) = shell.wait(QUIET, |_| false);
        if renders(&d) == last {
            break;
        }
        last = renders(&d);
    }
    let (before, start) = (shell.dump(), shell.bounds());
    // Advances GPUI's clock too, so a ticker or debounce would fire.
    let (_, after) = shell.wait(IDLE, |_| false);
    let idle = renders(&after) - renders(&before);
    j.guard("it draws no frames", idle == 0, json!({ "renders": idle }));
    j.guard(
        "its bounds hold",
        shell.bounds() == start,
        json!({ "moved": shell.bounds() != start }),
    );

    j.step("the bridge reads a visible window");
    let (first, second) = (
        shell.ask(json!({ "op": "state" })),
        shell.ask(json!({ "op": "state" })),
    );
    let drawn = renders(&second) - renders(&first);
    j.guard(
        "a read draws one frame",
        drawn == 1,
        json!({ "renders": drawn }),
    );

    j.step("the compositor stops presenting a visible window and the user moves to the Library");
    // As behind the Hyprland locker: visible, yet no frame comes to draw the dirty window.
    let (stale, read) = shell.ask_after_chord("nav.library", json!({ "op": "state" }));
    let drawn = renders(&read) - renders(&stale);
    j.guard(
        "a read paints it once and sees the Library",
        read["visible"] == json!(true) && drawn == 1 && !painted(&read, &card),
        json!({ "visible": read["visible"], "renders": drawn, "stale": painted(&read, &card) }),
    );
    j.guard(
        "the window does not resize",
        shell.bounds() == start,
        json!({ "moved": shell.bounds() != start }),
    );
    shell.chord("nav.back");
    let (back, _) = shell.wait(SETTLE, |d| painted(d, &card));
    assert!(back, "the project page paints again");

    j.step("the window is covered and the user moves to the Library");
    shell.set_visible(false);
    shell.chord("nav.library");
    // GPUI's test mode draws a dirty window even while hidden, so only the read's own frame shows.
    let stale = shell.dump();
    let read = shell.ask(json!({ "op": "state" }));
    let drawn = renders(&read) - renders(&stale);
    j.guard(
        "a read paints it once and sees the Library",
        read["visible"] == json!(false) && drawn == 1 && !painted(&read, &card),
        json!({ "visible": read["visible"], "renders": drawn }),
    );
    j.guard(
        "the window does not resize",
        shell.bounds() == start,
        json!({ "moved": shell.bounds() != start }),
    );

    shell.quit();
    j.finish();
}
