//! First run through the GPUI shell: Help starts it, each step finds its control, the Lead step
//! sends a real message, and Esc, Resume, Start over and Skip tour keep or end its place.
//! Needs `--features gpui`.

use std::time::Duration;

use gpui::{AppContext as _, Focusable as _};
use hyprlayer_desktop::features::tour::steps::SAFE_FIRST_TASK;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);

fn tour(d: &Value) -> &Value {
    &d["tour"]
}

fn at(d: &Value, step: &str) -> bool {
    tour(d)["active"]["step"] == json!(step)
}

fn active(d: &Value) -> Value {
    let a = &tour(d)["active"];
    json!({ "step": a["step"], "index": a["index"], "total": a["total"] })
}

/// The highlight is the tracked control grown by 2px on every side, as far as the window shows.
fn outlines(shell: &mut Shell, id: &str) -> bool {
    let window = shell.window;
    let view = shell
        .cx
        .update_window(window.into(), |_, window, _| window.viewport_size())
        .ok();
    let (anchor, highlight) = shell
        .cx
        .read(|cx| (Tracker::find(cx, id), Tracker::find(cx, "tour-highlight")));
    let near = |x: gpui::Pixels, y: gpui::Pixels| (f32::from(x) - f32::from(y)).abs() < 0.5;
    match (anchor, highlight, view) {
        (Some(a), Some(h), Some(view)) => {
            let grown = gpui::Bounds::new(
                gpui::point(a.origin.x - gpui::px(2.0), a.origin.y - gpui::px(2.0)),
                gpui::size(a.size.width + gpui::px(4.0), a.size.height + gpui::px(4.0)),
            );
            let want = grown.intersect(&gpui::Bounds::new(
                gpui::point(gpui::px(0.0), gpui::px(0.0)),
                view,
            ));
            near(h.origin.x, want.origin.x)
                && near(h.origin.y, want.origin.y)
                && near(h.size.width, want.size.width)
                && near(h.size.height, want.size.height)
        }
        _ => false,
    }
}

fn help_tour(shell: &mut Shell) -> bool {
    shell.chord("search.open");
    shell.type_text("Take the Tour");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "search:command:help.tour"));
    listed && shell.click("search:command:help.tour")
}

/// Esc goes to the shell when no field holds focus.
fn escape(shell: &mut Shell) {
    shell.nav(|n, window, cx| n.focus_handle(cx).focus(window, cx));
    shell.key("escape");
}

#[test]
fn gpui_tour() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_tour", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let row = format!("projects:{project}");
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("Help › Take the tour starts first run at its intro");
    let (card, _) = shell.wait(SETTLE, |d| {
        d["tour"]["decided"] == json!(true) && painted(d, &row)
    });
    let picked = help_tour(&mut shell);
    let (intro, d) = shell.wait(SETTLE, |d| at(d, "fr.intro") && painted(d, "tour-coach"));
    j.guard(
        "the intro shows unanchored over the scrim, with no card open",
        card && picked
            && intro
            && tour(&d)["view"]["intro"] == json!(true)
            && !painted(&d, "whats-new")
            && !painted(&d, "release-notes"),
        json!({ "active": active(&d), "anchored": tour(&d)["view"]["anchored"] }),
    );
    j.guard(
        "first run is the four steps this client can run; the rest are listed with a reason",
        tour(&d)["firstRun"]["stepIds"] == json!(["fr.intro", "fr.how", "fr.open", "fr.prompt"]),
        json!({ "skipped": tour(&d)["skipped"] }),
    );

    j.step("Next and Back move between steps");
    shell.click("tour-next");
    let (how, _) = shell.wait(SETTLE, |d| at(d, "fr.how"));
    shell.click("tour-back");
    let (back, _) = shell.wait(SETTLE, |d| at(d, "fr.intro") && !painted(d, "tour-back"));
    j.guard(
        "Next goes to the Lead's jobs and Back returns to the intro, which has no Back",
        how && back,
        json!({}),
    );

    j.step("the project step points at the project's row and waits for a click on it");
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.how"));
    shell.click("tour-next");
    let (found, d) = shell.wait(SETTLE, |d| {
        at(d, "fr.open")
            && tour(d)["active"]["search"] == json!("found")
            && painted(d, "tour-highlight")
    });
    j.guard(
        "it is anchored at the project's sidebar row, outlined 2px out, with the coach mark to its right",
        found && tour(&d)["active"]["target"] == json!(row) && outlines(&mut shell, &row) && tour(&d)["view"]["side"] == json!("right"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"] }),
    );
    shell.click("tour-next");
    let d = shell.dump();
    j.guard(
        "Next does nothing until the try-it is done",
        at(&d, "fr.open")
            && tour(&d)["active"]["tryIt"] == json!("waiting")
            && tour(&d)["view"]["canAdvance"] == json!(false),
        json!({ "tryIt": tour(&d)["active"]["tryIt"] }),
    );
    shell.click(&row);
    let (opened, d) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "a click on the row opens its board and completes the step",
        opened && d["shell"]["route"]["page"] == json!("board"),
        json!({ "page": d["shell"]["route"]["page"] }),
    );

    j.step("the Lead step points at the dock, fills its box, and completes on a sent message");
    shell.click("tour-next");
    let (docked, d) = shell.wait(SETTLE, |d| {
        at(d, "fr.prompt")
            && tour(d)["active"]["search"] == json!("found")
            && painted(d, "tour-highlight")
    });
    j.guard(
        "it is anchored at the Lead's dock, with the coach mark above it",
        docked
            && tour(&d)["active"]["target"] == json!("lead-dock")
            && outlines(&mut shell, "lead-dock")
            && tour(&d)["view"]["side"] == json!("top"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"] }),
    );
    shell.click("tour-use-prompt");
    let d = shell.dump();
    j.guard(
        "Put it in the Lead's box puts the safe first task in the dock",
        d["shell"]["lead"]["ask"] == json!(SAFE_FIRST_TASK),
        json!({}),
    );
    shell.key("enter");
    let (sent, d) = shell.wait(LEAD_START, |d| {
        d["shell"]["lead"]["ask"] == json!("") && tour(d)["active"]["tryIt"] == json!("done")
    });
    j.guard(
        "sending it completes the step, and Finish is enabled",
        sent && d["shell"]["toast"].is_null() && tour(&d)["view"]["canAdvance"] == json!(true),
        json!({ "tryIt": tour(&d)["active"]["tryIt"], "toast": d["shell"]["toast"] }),
    );
    j.guard(
        "the dock stays shut under the coach mark, rather than expanding on the send",
        d["shell"]["lead"]["dock"] == json!("closed") && outlines(&mut shell, "lead-dock"),
        json!({ "dock": d["shell"]["lead"]["dock"] }),
    );
    shell.click("tour-next");
    let (finished, d) = shell.wait(SETTLE, |d| tour(d)["firstRun"]["status"] == json!("done"));
    j.guard(
        "Finish ends first run with each step's feature seen",
        finished
            && tour(&d)["seen"] == json!(["lead.intro", "lead.how", "lead.open", "lead.prompt"]),
        json!({ "firstRun": tour(&d)["firstRun"]["status"], "seen": tour(&d)["seen"] }),
    );

    j.step("Esc pauses, and Resume in the status bar returns to the same step");
    help_tour(&mut shell);
    shell.wait(SETTLE, |d| at(d, "fr.intro"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.how"));
    escape(&mut shell);
    let (paused, d) = shell.wait(SETTLE, |d| {
        tour(d)["firstRun"]["status"] == json!("paused") && painted(d, "tour-resume")
    });
    j.guard(
        "the tour pauses where it was, and the status bar offers Resume",
        paused
            && tour(&d)["paused"]
                == json!({ "path": "firstRun", "step": "fr.how", "index": 1, "total": 4 })
            && !painted(&d, "tour-coach"),
        json!({ "paused": tour(&d)["paused"] }),
    );
    shell.click("tour-resume");
    let (popover, _) = shell.wait(SETTLE, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    let (resumed, d) = shell.wait(SETTLE, |d| at(d, "fr.how") && painted(d, "tour-coach"));
    j.guard(
        "Resume picks up at the same step, and the button goes",
        popover && resumed && !painted(&d, "tour-resume"),
        json!({ "active": active(&d) }),
    );

    j.step("Start over and Skip tour");
    escape(&mut shell);
    shell.wait(SETTLE, |d| painted(d, "tour-resume"));
    shell.click("tour-resume");
    shell.wait(SETTLE, |d| painted(d, "tour-resume-restart"));
    shell.click("tour-resume-restart");
    let (restarted, d) = shell.wait(SETTLE, |d| at(d, "fr.intro"));
    j.guard(
        "Start over runs first run again from its intro",
        restarted && tour(&d)["active"]["index"] == json!(0),
        json!({ "active": active(&d) }),
    );
    shell.click("tour-skip-tour");
    let (skipped, d) = shell.wait(SETTLE, |d| {
        tour(d)["firstRun"]["status"] == json!("skipped")
    });
    j.guard(
        "Skip tour ends it, with nothing left to resume",
        skipped
            && tour(&d)["active"].is_null()
            && tour(&d)["paused"].is_null()
            && !painted(&d, "tour-resume"),
        json!({ "firstRun": tour(&d)["firstRun"]["status"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
