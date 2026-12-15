//! What's new: the release notes card once per update, its notes under Settings › About, Help
//! reopening them with Feature tours to the tour's card, Show me starting the tour at its step,
//! and each release candidate's notes then the release's. The releases are fixtures, so no
//! changelog entry is needed for this crate's version. Needs `--features gpui`.

use std::time::Duration;

use gpui::AppContext as _;
use hyprlayer_client::client_identity::LEGACY_CLIENT_ID;
use hyprlayer_desktop::features::tour::release_notes::{self, Release};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{RELEASE_NOTES_FILE, Shell, page, painted, release, release_split};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

const RC1: &str = "1.4.0-rc.1";
const RC2: &str = "1.4.0-rc.2";
const FINAL: &str = "1.4.0";

/// More notes than the card shows, so See all changes has something to add, split so About groups them.
fn rc1() -> Release {
    release_split(
        RC1,
        "The first release candidate.",
        &[
            "Release candidates arrive first.",
            "Settings shows which channel this device follows.",
            "Updates install themselves on macOS and Windows.",
        ],
        &["Linux shows the command for your package manager."],
    )
}

fn rc2() -> Release {
    release(
        RC2,
        "The second release candidate.",
        &["Fixed what the first candidate broke."],
    )
}

fn release_1_4() -> Release {
    release(FINAL, "The release.", &["Everything from both candidates."])
}

fn label(version: &str) -> String {
    format!("WHAT’S NEW IN {version}")
}

fn tour(d: &Value) -> &Value {
    &d["tour"]
}

fn notes(d: &Value) -> &Value {
    &d["tour"]["releaseNotes"]
}

/// The settings chord's All settings, then About, as a user reaches this version's notes.
fn open_settings(shell: &mut Shell) -> bool {
    let (_, handled) = shell.chord("nav.settings");
    let link = "quick-settings:link:all-settings";
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, link));
    let clicked = handled && shown && shell.click(link);
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "settings-nav:about"));
    clicked && listed && shell.click("settings-nav:about")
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
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_whats_new", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open_fresh_on(&io, &sandbox, rc1());

    let entry = rc1().notes.expect("the fixture has notes");

    j.step("a fresh install with projects settles this version without a card");
    let (decided, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true)
    });
    let disk = on_disk_at(&shell.release_notes_file(), |v| {
        v["seenVersion"] == json!(RC1)
    });
    j.guard(
        "nothing opens on its own, and this version is recorded as seen",
        decided
            && !painted(&d, "release-notes")
            && !painted(&d, "whats-new")
            && tour(&d)["cardOpen"] == json!(false)
            && notes(&d)["seenVersion"] == json!(RC1)
            && disk["seenVersion"] == json!(RC1),
        json!({ "seenVersion": notes(&d)["seenVersion"], "onDisk": disk["seenVersion"] }),
    );
    j.guard(
        "first run does not start for a profile that has projects",
        tour(&d)["firstRun"]["status"] == json!("new") && tour(&d)["active"].is_null(),
        json!({ "firstRun": tour(&d)["firstRun"]["status"] }),
    );
    j.guard(
        "the tour store was written at launch, so a relaunch counts as stored",
        tour(&d)["storedAtLaunch"] == json!(false) && shell.tour_file().is_file(),
        json!({ "storedAtLaunch": tour(&d)["storedAtLaunch"] }),
    );

    j.step("the first launch of an update shows its notes once");
    let mut shell = shell.reopen_after(&io, &sandbox, |dir| {
        std::fs::remove_file(dir.join(RELEASE_NOTES_FILE)).expect("drop the notes store");
    });
    let (opened, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, "release-notes")
    });
    let shown = &notes(&d)["shown"];
    let more = entry.notes.len() > release_notes::SHOWN_NOTES;
    j.guard(
        "the card shows this version's summary and at most three of its notes",
        opened
            && shown["label"] == json!(label(RC1))
            && shown["summary"] == json!(entry.summary)
            && shown["notes"]
                == json!(
                    entry
                        .notes
                        .iter()
                        .take(release_notes::SHOWN_NOTES)
                        .collect::<Vec<_>>()
                ),
        json!({ "opened": opened }),
    );
    j.guard(
        "See all changes shows only when there are more notes than that",
        shown["seeAll"] == json!(more) && painted(&d, "release-notes-all") == more,
        json!({}),
    );
    j.guard(
        "the tour's own card stays closed",
        tour(&d)["cardOpen"] == json!(false) && !painted(&d, "whats-new"),
        json!({ "cardOpen": tour(&d)["cardOpen"] }),
    );

    j.step("its ✕ settles this version, and a relaunch shows no card");
    shell.click("release-notes-dismiss");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, "release-notes"));
    let disk = on_disk_at(&shell.release_notes_file(), |v| {
        v["seenVersion"] == json!(RC1)
    });
    j.guard(
        "the card closes and records this version, in memory and on disk",
        closed && notes(&d)["open"].is_null() && disk["seenVersion"] == json!(RC1),
        json!({ "onDisk": disk["seenVersion"] }),
    );
    let mut shell = shell.reopen(&io, &sandbox);
    let (decided, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true)
    });
    j.guard(
        "the relaunch keeps it closed",
        decided && notes(&d)["open"].is_null() && !painted(&d, "release-notes"),
        json!({ "open": notes(&d)["open"] }),
    );

    j.step("Settings › About leaves this version's notes to an open card");
    let file = shell.release_notes_file();
    let mut shell = shell.reopen_after(&io, &sandbox, |_| {
        std::fs::write(&file, json!({ "seenVersion": "0.0.1" }).to_string())
            .expect("set the notes store back");
    });
    let (again, _) = shell.wait(SETTLE, |d| connected(d) && painted(d, "release-notes"));
    let opened = open_settings(&mut shell);
    let (visited, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings:updates")
    });
    j.guard(
        "About leaves the notes to the open card, and the visit doesn't count them as seen",
        again
            && opened
            && visited
            && painted(&d, "release-notes")
            && !painted(&d, "settings-release-notes")
            && d["shell"]["settings"]["page"]["releaseNotes"].is_null()
            && notes(&d)["seenVersion"] == json!("0.0.1"),
        json!({ "seenVersion": notes(&d)["seenVersion"] }),
    );
    shell.click("release-notes-dismiss");
    let (closed, d) = shell.wait(SETTLE, |d| {
        !painted(d, "release-notes") && notes(d)["seenVersion"] == json!(RC1)
    });
    j.guard(
        "closing the card there doesn't bring them up in its place",
        closed
            && !painted(&d, "settings-release-notes")
            && d["shell"]["settings"]["page"]["releaseNotes"].is_null(),
        json!({ "releaseNotes": d["shell"]["settings"]["page"]["releaseNotes"] }),
    );

    j.step("See all changes lists every note in About, for that visit");
    let file = shell.release_notes_file();
    let mut shell = shell.reopen_after(&io, &sandbox, |_| {
        std::fs::write(&file, json!({ "seenVersion": "0.0.1" }).to_string())
            .expect("set the notes store back");
    });
    let (home, _) = shell.wait(SETTLE, |d| connected(d) && painted(d, "release-notes"));
    let clicked = shell.click(if more {
        "release-notes-all"
    } else {
        "release-notes-dismiss"
    });
    let (closed, d) = shell.wait(SETTLE, |d| {
        !painted(d, "release-notes")
            && (!more || (page(d) == "settings" && painted(d, "settings-release-notes")))
    });
    j.guard(
        "the card closes, and with more notes than it shows, About lists them all",
        home && clicked
            && closed
            && notes(&d)["open"].is_null()
            && (!more
                || d["shell"]["settings"]["page"]["releaseNotes"]["notes"]
                    == json!(entry.notes.len())),
        json!({ "seenVersion": notes(&d)["seenVersion"] }),
    );
    let groups = &d["shell"]["settings"]["page"]["releaseNotes"]["groups"];
    j.guard(
        "About lists them under Improvements and Fixes",
        !more
            || *groups
                == json!([
                    { "title": "Improvements", "notes": entry.improvements.len() },
                    { "title": "Fixes", "notes": entry.fixes.len() },
                ]),
        json!({ "groups": groups }),
    );
    if more {
        shell.chord("nav.back");
    }
    let (left, _) = shell.wait(SETTLE, |d| page(d) != "settings");
    let reopened = open_settings(&mut shell);
    let (back, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings:updates")
    });
    j.guard(
        "the next visit leaves them out",
        left && reopened
            && back
            && !painted(&d, "settings-release-notes")
            && d["shell"]["settings"]["page"]["releaseNotes"].is_null(),
        json!({ "releaseNotes": d["shell"]["settings"]["page"]["releaseNotes"] }),
    );
    shell.chord("nav.back");

    j.step("Help › What's new opens this build's notes, and Feature tours the tour's card");
    let picked = help(&mut shell, "What's New", "help.whatsNew");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "release-notes"));
    j.guard(
        "it shows this build's notes again, labelled with its version",
        picked && shown && notes(&d)["shown"]["label"] == json!(label(RC1)),
        json!({ "label": notes(&d)["shown"]["label"] }),
    );
    shell.click("release-notes-tours");
    let (opened, d) = shell.wait(SETTLE, |d| painted(d, "whats-new"));
    let rows = ["wn.remote", "wn.resume", "wn.server"].map(|id| format!("whats-new-show:{id}"));
    j.guard(
        "it lists the three help steps, with the walkthrough on top",
        opened
            && !painted(&d, "release-notes")
            && tour(&d)["card"]["since"] == json!("0.8.24")
            && tour(&d)["card"]["replay"] == json!(false)
            && rows.iter().all(|r| painted(&d, r))
            && painted(&d, "whats-new-walkthrough"),
        json!({ "card": tour(&d)["card"] }),
    );
    let icons: Vec<Value> = tour(&d)["card"]["rows"]
        .as_array()
        .map(|rows| rows.iter().map(|r| r["icon"].clone()).collect())
        .unwrap_or_default();
    j.guard(
        "each row takes `WhatsNewCard`'s icon, a phone for Remote Control",
        icons == [json!("LeadRemote"), json!("History"), json!("Server")],
        json!({ "icons": icons }),
    );
    shell.click("whats-new-later");
    let (closed, d) = shell.wait(SETTLE, |d| tour(d)["cardOpen"] == json!(false));
    let disk = on_disk(&shell, |v| v["lastSeenVersion"] == json!(RC1));
    j.guard(
        "Later closes it and records this version as seen, in memory and on disk",
        closed
            && !painted(&d, "whats-new")
            && tour(&d)["lastSeenVersion"] == json!(RC1)
            && disk["lastSeenVersion"] == json!(RC1),
        json!({ "lastSeenVersion": tour(&d)["lastSeenVersion"], "onDisk": disk["lastSeenVersion"] }),
    );

    j.step("Feature tours replays the newest version once nothing is new");
    let picked = help(&mut shell, "What's New", "help.whatsNew");
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, "release-notes"));
    shell.click("release-notes-tours");
    let (replayed, d) = shell.wait(SETTLE, |d| painted(d, "whats-new"));
    j.guard(
        "the card shows the newest version's steps as a replay",
        picked
            && shown
            && replayed
            && tour(&d)["card"]["replay"] == json!(true)
            && tour(&d)["card"]["label"] == json!("FEATURE TOURS"),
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
            && tour(&d)["active"]["index"] == json!(2)
            && tour(&d)["active"]["total"] == json!(3)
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
            ["server.button", "agents.resume", "lead.remoteControl"]
                .iter()
                .all(|f| s.contains(&json!(f)))
        }),
        json!({ "whatsNew": tour(&d)["whatsNew"]["status"], "seen": tour(&d)["seen"] }),
    );

    j.step("each release candidate shows its own notes, then the release shows its");
    let mut shell = shell;
    for next in [rc2(), release_1_4()] {
        let version = next.version.clone();
        let entry = next.notes.clone().expect("the fixture has notes");
        shell = shell.update_to(&io, &sandbox, next);
        let (opened, d) = shell.wait(SETTLE, |d| {
            connected(d) && tour(d)["decided"] == json!(true) && painted(d, "release-notes")
        });
        let shown = &notes(&d)["shown"];
        j.guard(
            &format!("{version} opens the card with its own summary and notes"),
            opened
                && shown["label"] == json!(label(&version))
                && shown["summary"] == json!(entry.summary)
                && shown["notes"] == json!(entry.notes),
            json!({ "label": shown["label"], "notes": shown["notes"] }),
        );
        shell.click("release-notes-dismiss");
        let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "release-notes"));
        let disk = on_disk_at(&shell.release_notes_file(), |v| {
            v["seenVersion"] == json!(version)
        });
        j.guard(
            &format!("its ✕ records {version} as seen"),
            closed && disk["seenVersion"] == json!(version),
            json!({ "onDisk": disk["seenVersion"] }),
        );
    }

    j.step("a user upgrading from a 0.9.x install sees the release notes card on first launch");
    let files = [shell.tour_file(), shell.release_notes_file()];
    let mut shell = shell.reopen_after(&io, &sandbox, |config| {
        for file in &files {
            std::fs::remove_file(file).expect("no client of ours has run on this profile");
        }
        std::fs::write(
            config.join(LEGACY_CLIENT_ID),
            "7b0c7f0e-4f3f-4f0e-9d0a-2b9d3c1f5a11",
        )
        .expect("the 0.9.x install left its client id");
    });
    let (opened, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true)
    });
    j.guard(
        "the card is up with this version's notes",
        opened
            && painted(&d, "release-notes")
            && notes(&d)["shown"]["label"] == json!(label(FINAL)),
        json!({ "label": notes(&d)["shown"]["label"] }),
    );
    shell.click("release-notes-dismiss");
    let disk = on_disk_at(&shell.release_notes_file(), |v| {
        v["seenVersion"] == json!(FINAL)
    });
    let mut shell = shell.reopen(&io, &sandbox);
    let (decided, d) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true)
    });
    j.guard(
        "its ✕ records the version, and the next launch is quiet",
        disk["seenVersion"] == json!(FINAL) && decided && !painted(&d, "release-notes"),
        json!({ "onDisk": disk["seenVersion"], "open": notes(&d)["open"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
