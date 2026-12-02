//! The what's-new card: once per version on its own, Later settling it, a replay from Help,
//! and Show me starting the tour at its step. Needs `--features gpui`.

use std::time::Duration;

use gpui::AppContext as _;
use hyprlayer_desktop::features::tour::APP_VERSION;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

fn tour(d: &Value) -> &Value {
    &d["tour"]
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

fn connected(d: &Value) -> bool {
    d["connection"]["state"] == json!("connected")
}

fn on_disk(shell: &Shell, done: impl Fn(&Value) -> bool) -> Value {
    on_disk_at(&shell.tour_file(), done)
}

/// The store on disk once its writer has caught up with `done`.
fn on_disk_at(file: &std::path::Path, done: impl Fn(&Value) -> bool) -> Value {
    (0..100)
        .find_map(|_| {
            std::fs::read_to_string(file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .filter(|v| done(v))
                .or_else(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    None
                })
        })
        .unwrap_or(Value::Null)
}

/// Help › What's new, through the search palette as a user reaches it.
fn help(shell: &mut Shell, query: &str, id: &str) -> bool {
    shell.chord("search.open");
    shell.type_text(query);
    let key = format!("search:command:{id}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &key));
    listed && shell.click(&key)
}

#[test]
fn gpui_whats_new() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_whats_new", &sandbox);
    j.alias(APP_VERSION, "$VERSION");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("an upgrade with projects and no tour store gets the card once");
    let (opened, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, "whats-new")
    });
    j.guard(
        "the card opens on its own, for what shipped since the last release before the tour",
        opened
            && tour(&d)["card"]["since"] == json!("0.8.24")
            && tour(&d)["card"]["replay"] == json!(false),
        json!({ "card": tour(&d)["card"] }),
    );
    j.guard(
        "first run does not start for a profile that has projects",
        tour(&d)["firstRun"]["status"] == json!("new") && tour(&d)["active"].is_null(),
        json!({ "firstRun": tour(&d)["firstRun"]["status"] }),
    );
    let rows = ["wn.resume", "wn.server"].map(|id| format!("whats-new-show:{id}"));
    j.guard(
        "it lists only the steps this client can run, with the walkthrough on top",
        rows.iter().all(|r| painted(&d, r))
            && !painted(&d, "whats-new-show:wn.remote")
            && painted(&d, "whats-new-walkthrough"),
        json!({ "rows": rows }),
    );
    j.guard(
        "the store was written at launch, so a relaunch counts as stored",
        tour(&d)["storedAtLaunch"] == json!(false) && shell.tour_file().is_file(),
        json!({ "storedAtLaunch": tour(&d)["storedAtLaunch"] }),
    );

    j.step("Later settles this version");
    shell.click("whats-new-later");
    let (closed, d) = shell.wait(SETTLE, |d| tour(d)["cardOpen"] == json!(false));
    let disk = on_disk(&shell, |v| v["lastSeenVersion"] == json!(APP_VERSION));
    j.guard(
        "the card closes and records this version as seen, in memory and on disk",
        closed
            && !painted(&d, "whats-new")
            && tour(&d)["lastSeenVersion"] == json!(APP_VERSION)
            && disk["lastSeenVersion"] == json!(APP_VERSION),
        json!({ "lastSeenVersion": tour(&d)["lastSeenVersion"], "onDisk": disk["lastSeenVersion"] }),
    );

    j.step("a relaunch shows no card");
    let mut shell = shell.reopen(&io, &sandbox);
    let (decided, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true)
    });
    j.guard(
        "the stored store keeps the card closed",
        decided
            && tour(&d)["cardOpen"] == json!(false)
            && tour(&d)["storedAtLaunch"] == json!(true),
        json!({ "cardOpen": tour(&d)["cardOpen"], "storedAtLaunch": tour(&d)["storedAtLaunch"] }),
    );

    j.step("a store set back to the release before brings the card back, once");
    let file = shell.tour_file();
    let mut shell = shell.reopen_after(&io, &sandbox, |_| {
        let mut stored = on_disk_at(&file, |v| v["lastSeenVersion"] == json!(APP_VERSION));
        stored["lastSeenVersion"] = json!("0.8.24");
        std::fs::write(&file, stored.to_string()).expect("set the store back");
    });
    let (again, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, "whats-new")
    });
    j.guard(
        "the card opens again for the same steps",
        again && tour(&d)["card"]["since"] == json!("0.8.24"),
        json!({ "since": tour(&d)["card"]["since"], "rows": tour(&d)["card"]["rows"] }),
    );
    shell.click("whats-new-dismiss");
    let (dismissed, d) = shell.wait(SETTLE, |d| tour(d)["cardOpen"] == json!(false));
    j.guard(
        "its ✕ settles the version as Later does",
        dismissed && tour(&d)["lastSeenVersion"] == json!(APP_VERSION),
        json!({ "lastSeenVersion": tour(&d)["lastSeenVersion"] }),
    );

    j.step("Help › What's new replays the newest version once nothing is new");
    let picked = help(&mut shell, "What's New", "help.whatsNew");
    let (replayed, d) = shell.wait(SETTLE, |d| painted(d, "whats-new"));
    j.guard(
        "the card shows the newest version's steps as a replay",
        picked
            && replayed
            && tour(&d)["card"]["replay"] == json!(true)
            && tour(&d)["card"]["label"] == json!("WHAT’S NEW IN 0.8.25"),
        json!({ "card": tour(&d)["card"] }),
    );

    j.step("Show me starts what's new at that step, pointing at its control");
    shell.click("whats-new-show:wn.server");
    let (anchored, d) = shell.wait(SETTLE, |d| {
        tour(d)["active"]["search"] == json!("found") && painted(d, "tour-highlight")
    });
    let around = outlines(&mut shell, "status");
    j.guard(
        "the step is the server button's, anchored at the status bar's Server",
        anchored
            && tour(&d)["active"]["path"] == json!("whatsNew")
            && tour(&d)["active"]["step"] == json!("wn.server")
            && tour(&d)["active"]["index"] == json!(1)
            && tour(&d)["active"]["target"] == json!("status"),
        json!({ "active": { "step": tour(&d)["active"]["step"], "index": tour(&d)["active"]["index"], "total": tour(&d)["active"]["total"], "target": tour(&d)["active"]["target"] } }),
    );
    j.guard(
        "the highlight outlines the button 2px out, and the card has closed",
        around && !painted(&d, "whats-new"),
        json!({}),
    );
    j.guard(
        "the coach mark sits above it",
        tour(&d)["view"]["side"] == json!("top") && painted(&d, "tour-coach"),
        json!({ "side": tour(&d)["view"]["side"] }),
    );
    shell.click("tour-next");
    let (done, d) = shell.wait(SETTLE, |d| tour(d)["whatsNew"]["status"] == json!("done"));
    j.guard(
        "Done on the last step finishes what's new and marks its features seen",
        done && tour(&d)["seen"].as_array().is_some_and(|s| {
            s.contains(&json!("server.button")) && s.contains(&json!("agents.resume"))
        }),
        json!({ "whatsNew": tour(&d)["whatsNew"]["status"], "seen": tour(&d)["seen"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
