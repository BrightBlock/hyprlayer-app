//! What's new: the release notes card once per update, its notes under Settings › About, Help
//! reopening them with Feature tours to the tour's card, Show me starting the tour at its step,
//! and each release candidate's notes then the release's. The releases are fixtures, so no
//! changelog entry is needed for this crate's version. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_client::client_identity::LEGACY_CLIENT_ID;
use hyprlayer_desktop::features::tour::release_notes::{self, Release};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{RELEASE_NOTES_FILE, Shell, page, painted, release, release_split};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);

const RC1: &str = "1.4.0-rc.1";
const RC2: &str = "1.4.0-rc.2";
const FINAL: &str = "1.4.0";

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

fn connected(d: &Value) -> bool {
    d["connection"]["state"] == json!("connected")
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
    let project = io
        .handle()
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
        "the release notes card offers Take the Merge queue tour and no Feature tours card",
        painted(&d, "release-notes-tours") && !painted(&d, "whats-new"),
        json!({ "tourButton": painted(&d, "release-notes-tours") }),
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

    j.step("Help › What's new opens this build's notes, and Take the Merge queue tour starts it");
    let picked = help(&mut shell, "What's New", "help.whatsNew");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "release-notes"));
    j.guard(
        "it shows this build's notes again, labelled with its version",
        picked && shown && notes(&d)["shown"]["label"] == json!(label(RC1)),
        json!({ "label": notes(&d)["shown"]["label"] }),
    );
    shell.click("release-notes-tours");
    let (started, d) = shell.wait(SETTLE, |d| {
        tour(d)["active"]["path"] == json!("mergeQueue")
            && tour(d)["active"]["step"] == json!("mq.intro")
            && painted(d, "tour-coach")
    });
    j.guard(
        "Take the Merge queue tour closes the notes card and opens the practice board at step 1",
        started
            && !painted(&d, "release-notes")
            && tour(&d)["practice"] == json!(true)
            && tour(&d)["active"]["total"] == json!(6),
        json!({ "active": tour(&d)["active"], "practice": tour(&d)["practice"] }),
    );
    shell.click("tour-skip-tour");
    let (ended, d) = shell.wait(SETTLE, |d| {
        tour(d)["mergeQueue"]["status"] == json!("skipped")
    });
    j.guard(
        "Skip tour ends the Merge queue tour and leaves practice mode",
        ended && tour(&d)["active"].is_null() && tour(&d)["practice"] == json!(false),
        json!({ "mergeQueue": tour(&d)["mergeQueue"]["status"] }),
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

    j.step("the rings notice shows once on upgrade in Volt Match theme, never on fresh installs or explicit/other styles");
    io.handle()
        .block_on(create_workstream(&mut j, &client, &project, "Ring check"));
    let project_btn = format!("projects:{project}");
    let settled_notes = json!({ "seenVersion": "999.0.0" }).to_string();
    let old_tour = json!({
        "lastSeenVersion": "0.11.0",
        "seen": [],
        "firstRun": { "status": "done", "stepIds": [], "index": 0 },
        "mergeQueue": { "status": "done", "stepIds": [], "index": 0 },
        "projectPath": null,
    })
    .to_string();
    let state_json = |theme: &str, theme_v2: Option<&str>, critters: Option<&str>| {
        let mut appearance = json!({
            "theme": theme,
            "explicit": true,
            "zoom": 0,
            "text_size": "default",
            "sans_font": "inter",
            "mono_font": "jetbrains-mono",
            "terminal_font_size": 12
        });
        if let Some(v2) = theme_v2 {
            appearance["theme_v2"] = json!(v2);
        }
        if let Some(c) = critters {
            appearance["critters"] = json!(c);
        }
        json!({ "appearance": appearance }).to_string()
    };

    let mut shell = shell.reopen_after(&io, &sandbox, |config| {
        for name in [
            "native-tour.json",
            RELEASE_NOTES_FILE,
            LEGACY_CLIENT_ID,
            "native-client-state.json",
        ] {
            let _ = std::fs::remove_file(config.join(name));
        }
    });
    let (fresh_ready, _) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, &project_btn)
    });
    shell.click(&project_btn);
    let (_, d_fresh) = shell.wait(SETTLE, |d| d["shell"]["route"]["project"] == json!(project));
    let fresh_quiet =
        fresh_ready && !painted(&d_fresh, "tour-coach") && tour(&d_fresh)["active"].is_null();

    let mut quiet_cases = Vec::new();
    for (label, state) in [
        (
            "classic",
            state_json("system", Some("volt"), Some("classic")),
        ),
        ("sci-fi", state_json("system", Some("volt"), Some("sci-fi"))),
        ("dark-theme", state_json("dark", None, None)),
    ] {
        shell = shell.reopen_after(&io, &sandbox, |config| {
            std::fs::write(config.join("native-tour.json"), &old_tour).expect("write old tour");
            std::fs::write(config.join(RELEASE_NOTES_FILE), &settled_notes).expect("settle notes");
            std::fs::write(config.join("native-client-state.json"), &state).expect("write state");
        });
        let (ok, _) = shell.wait(SETTLE, |d| {
            connected(d) && tour(d)["decided"] == json!(true) && painted(d, &project_btn)
        });
        shell.click(&project_btn);
        let (_, d) = shell.wait(SETTLE, |d| d["shell"]["route"]["project"] == json!(project));
        quiet_cases.push((
            label,
            ok && !painted(&d, "tour-coach") && tour(&d)["active"].is_null(),
        ));
    }
    let all_non_default_quiet = quiet_cases.iter().all(|(_, ok)| *ok);

    shell = shell.reopen_after(&io, &sandbox, |config| {
        std::fs::write(config.join("native-tour.json"), &old_tour).expect("write old tour");
        std::fs::write(config.join(RELEASE_NOTES_FILE), &settled_notes).expect("settle notes");
        let _ = std::fs::remove_file(config.join("native-client-state.json"));
    });
    let (upg_ready, _) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, &project_btn)
    });
    shell.click(&project_btn);
    let (shown, d_shown) = shell.wait(SETTLE, |d| {
        painted(d, "tour-coach")
            && tour(d)["active"]["step"] == json!("wn.rings")
            && painted(d, "tour-action")
            && painted(d, "tour-next")
    });
    let clicked_change = shell.click("tour-action");
    let (opened_critters, d_settings) = shell.wait(SETTLE, |d| {
        page(d) == "settings"
            && d["shell"]["settings"]["section"] == json!("appearance")
            && painted(d, "settings:critters-row")
            && !painted(d, "tour-coach")
    });
    let seen_on_disk = on_disk_at(&shell.tour_file(), |v| {
        v["seen"]
            .as_array()
            .is_some_and(|arr| arr.contains(&json!("critters.rings")))
    });
    let mut shell = shell.reopen(&io, &sandbox);
    let (reopen_ready, _) = shell.wait(SETTLE, |d| {
        connected(d) && tour(d)["decided"] == json!(true) && painted(d, &project_btn)
    });
    shell.click(&project_btn);
    let (_, d_after) = shell.wait(SETTLE, |d| d["shell"]["route"]["project"] == json!(project));
    let quiet_after_seen =
        reopen_ready && !painted(&d_after, "tour-coach") && tour(&d_after)["active"].is_null();

    j.guard(
        "new installs, explicit Classic/Sci-fi, and other themes stay quiet; upgraded Volt Match theme shows once and Change look opens Critters settings",
        fresh_quiet
            && all_non_default_quiet
            && upg_ready
            && shown
            && tour(&d_shown)["active"]["anchor"] == json!("sidebar.ring")
            && clicked_change
            && opened_critters
            && d_settings["tour"]["seen"]
                .as_array()
                .is_some_and(|arr| arr.contains(&json!("critters.rings")))
            && seen_on_disk["seen"]
                .as_array()
                .is_some_and(|arr| arr.contains(&json!("critters.rings")))
            && quiet_after_seen,
        json!({
            "freshQuiet": fresh_quiet,
            "quietCases": quiet_cases,
            "shown": shown,
            "openedCritters": opened_critters,
            "quietAfterSeen": quiet_after_seen,
        }),
    );

    j.step("Escape and tour commands work across surfaces while the rings notice is still unseen");
    let mut shell = shell.reopen_after(&io, &sandbox, |config| {
        std::fs::write(config.join("native-tour.json"), &old_tour).expect("write old tour");
        std::fs::write(config.join(RELEASE_NOTES_FILE), &settled_notes).expect("settle notes");
        let _ = std::fs::remove_file(config.join("native-client-state.json"));
    });
    let (unseen_ready, d_home) = shell.wait(SETTLE, |d| {
        connected(d)
            && tour(d)["decided"] == json!(true)
            && page(d) == "home"
            && painted(d, &project_btn)
    });
    let starts_unseen = !tour(&d_home)["seen"]
        .as_array()
        .is_some_and(|arr| arr.contains(&json!("critters.rings")));

    shell.key("escape");
    let (home_ok, _) = shell.wait(SETTLE, |d| page(d) == "home");

    shell.chord("nav.settings");
    let (popover_opened, _) =
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:all-settings"));
    shell.key("escape");
    let (popover_closed, _) =
        shell.wait(SETTLE, |d| !painted(d, "quick-settings:link:all-settings"));

    let opened_settings = open_settings(&mut shell);
    let (in_settings, _) = shell.wait(SETTLE, |d| page(d) == "settings");
    shell.key("escape");
    let (left_settings, _) = shell.wait(SETTLE, |d| page(d) == "home");

    shell.chord("search.open");
    let (search_opened, _) = shell.wait(SETTLE, |d| !d["shell"]["overlay"].is_null());
    shell.key("escape");
    let (search_closed, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());

    shell.chord("nav.library");
    let (on_library, _) = shell.wait(SETTLE, |d| page(d) == "library");
    shell.resize(760.0, 800.0);
    let (narrow, _) = shell.wait(SETTLE, |d| d["shell"]["narrow"] == json!(true));
    shell.chord("view.toggleProjectSidebar");
    let (drawer_opened, _) = shell.wait(SETTLE, |d| d["shell"]["drawer"] == json!("library"));
    shell.key("escape");
    let (drawer_closed, _) = shell.wait(SETTLE, |d| d["shell"]["drawer"].is_null());
    shell.resize(1280.0, 800.0);
    shell.chord("nav.dashboard");
    let (back_home, _) = shell.wait(SETTLE, |d| page(d) == "home");

    shell.chord("nav.settings");
    let (qs_for_wn, _) = shell.wait(SETTLE, |d| painted(d, "quick-settings:link:whats-new"));
    let clicked_qs_wn = qs_for_wn && shell.click("quick-settings:link:whats-new");
    let (qs_wn_shown, _) = shell.wait(SETTLE, |d| painted(d, "release-notes"));
    shell.click("release-notes-dismiss");
    let (qs_wn_closed, _) = shell.wait(SETTLE, |d| !painted(d, "release-notes"));

    let search_wn_picked = help(&mut shell, "What's New", "help.whatsNew");
    let (search_wn_shown, _) = shell.wait(SETTLE, |d| painted(d, "release-notes"));
    shell.click("release-notes-dismiss");
    let (search_wn_closed, _) = shell.wait(SETTLE, |d| !painted(d, "release-notes"));

    let search_tour_picked = help(&mut shell, "Take the Tour", "help.tour");
    let (search_tour_shown, _) = shell.wait(SETTLE, |d| {
        painted(d, "tour-coach") && tour(d)["active"]["path"] == json!("firstRun")
    });
    shell.click("tour-skip-tour");
    let (search_tour_ended, _) = shell.wait(SETTLE, |d| tour(d)["active"].is_null());

    shell.chord("nav.settings");
    let (qs_for_tour, _) = shell.wait(SETTLE, |d| painted(d, "quick-settings:link:tour"));
    let opened_mq = qs_for_tour
        && shell.click("quick-settings:link:tour")
        && shell
            .wait(SETTLE, |d| painted(d, "quick-settings:tour:merge-queue"))
            .0
        && shell.click("quick-settings:tour:merge-queue");
    let (in_practice, _) = shell.wait(SETTLE, |d| tour(d)["practice"] == json!(true));
    let (nav_left_practice, _) = if in_practice {
        shell.nav(|n, _, cx| n.go(hyprlayer_desktop::navigation::Route::Settings, cx));
        shell.wait(SETTLE, |d| {
            tour(d)["practice"] == json!(false) && page(d) == "settings"
        })
    } else {
        (false, Value::Null)
    };
    shell.key("escape");
    let (left_settings_after_practice, _) = shell.wait(SETTLE, |d| page(d) == "home");

    shell.click(&project_btn);
    let (rings_shown, _) = shell.wait(SETTLE, |d| {
        painted(d, "tour-coach") && tour(d)["active"]["step"] == json!("wn.rings")
    });
    shell.chord("nav.settings");
    let (popover_over_rings, _) =
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:all-settings"));
    shell.key("escape");
    let (popover_closed_first, _) = shell.wait(SETTLE, |d| {
        !painted(d, "quick-settings:link:all-settings")
            && painted(d, "tour-coach")
            && tour(d)["active"]["step"] == json!("wn.rings")
    });
    shell.key("escape");
    let (rings_dismissed, d_dismissed) = shell.wait(SETTLE, |d| {
        !painted(d, "tour-coach")
            && tour(d)["active"].is_null()
            && tour(d)["seen"]
                .as_array()
                .is_some_and(|arr| arr.contains(&json!("critters.rings")))
    });

    j.guard(
        "Escape and tour commands do not panic while the rings notice is unseen, and Escape closes popovers before dismissing the notice",
        unseen_ready
            && starts_unseen
            && home_ok
            && popover_opened
            && popover_closed
            && opened_settings
            && in_settings
            && left_settings
            && search_opened
            && search_closed
            && on_library
            && narrow
            && drawer_opened
            && drawer_closed
            && back_home
            && clicked_qs_wn
            && qs_wn_shown
            && qs_wn_closed
            && search_wn_picked
            && search_wn_shown
            && search_wn_closed
            && search_tour_picked
            && search_tour_shown
            && search_tour_ended
            && opened_mq
            && in_practice
            && nav_left_practice
            && left_settings_after_practice
            && rings_shown
            && popover_over_rings
            && popover_closed_first
            && rings_dismissed
            && d_dismissed["tour"]["seen"]
                .as_array()
                .is_some_and(|arr| arr.contains(&json!("critters.rings"))),
        json!({
            "homeOk": home_ok,
            "popover": popover_opened && popover_closed,
            "settings": opened_settings && in_settings && left_settings,
            "search": search_opened && search_closed,
            "drawer": on_library && narrow && drawer_opened && drawer_closed,
            "whatsNew": clicked_qs_wn && qs_wn_shown && qs_wn_closed && search_wn_picked && search_wn_shown && search_wn_closed,
            "takeTour": search_tour_picked && search_tour_shown && search_tour_ended,
            "practiceNav": opened_mq && in_practice && nav_left_practice && left_settings_after_practice,
            "boardRings": rings_shown && popover_over_rings && popover_closed_first && rings_dismissed,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
