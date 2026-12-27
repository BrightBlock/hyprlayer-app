//! The hosts surfaces on every platform, with an ssh that reaches nothing: the Servers page adds,
//! validates, tests, edits and removes hosts in `hosts.json`; the status-bar menu switches behind
//! a confirm; a failed write keeps the draft; and a launch that never connects blocks behind the
//! server dialog. Needs `--features gpui`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use hyprlayer_client::hosts::{self, Host, HostsChange, HostsFile};
use hyprlayer_client::paths::AppPaths;
use hyprlayer_client::ssh::Ssh;
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, page, painted, unreachable_ssh};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);

fn servers(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]
}

fn row<'a>(d: &'a Value, key: &str) -> Option<&'a Value> {
    servers(d)["rows"]
        .as_array()?
        .iter()
        .find(|r| r["key"] == json!(key))
}

fn saved(config: &Path) -> HostsFile {
    hosts::load(config)
}

fn destinations(file: &HostsFile) -> Vec<String> {
    file.hosts.iter().map(|h| h.destination.clone()).collect()
}

fn hosts_model(d: &Value) -> &Value {
    &d["hosts"]["model"]
}

#[test]
fn gpui_hosts() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_hosts", &sandbox);
    j.alias(
        format!("v{}", hyprlayer_server::VERSION),
        "v$SERVER_VERSION",
    );
    let _server = io.handle().block_on(Server::start(&sandbox));
    let config_dir = sandbox.root.join("desktop").join("config");
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", |config| Config {
        ssh: Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        ..config
    });

    j.step("open the Servers page");
    let (up, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    // The chord opens quick settings, whose Servers link opens the page.
    let (_, handled) = shell.chord("nav.settings");
    shell.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
    shell.click("quick-settings:link:servers");
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted(d, "servers-page")
            && row(d, "local").is_some_and(|r| {
                r["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.ends_with("worktrees"))
            })
    });
    j.guard(
        "nav.settings and its Servers section show this machine as the connected default",
        up && handled
            && shown
            && page(&d) == "settings"
            && row(&d, "local").is_some_and(|r| {
                r["connected"] == json!(true)
                    && r["default"] == json!(true)
                    && r["state"] == json!("ok")
            }),
        json!({ "rows": servers(&d)["rows"] }),
    );

    j.step("a destination ssh would misread is refused before it is saved");
    let refused: Vec<Value> = ["-oProxyCommand=sh", "local", "https://devbox", "two words"]
        .into_iter()
        .map(|bad| {
            shell.fill("servers-add-destination", bad);
            let d = shell.dump();
            shell.click("servers-add");
            json!({ "typed": bad, "error": servers(&d)["addError"] })
        })
        .collect();
    let all_refused = refused.iter().all(|r| r["error"].is_string());
    j.guard(
        "each names its problem, and Add server writes nothing",
        all_refused && !config_dir.join("hosts.json").exists(),
        json!({ "refused": refused }),
    );

    j.step("add a host; its test runs and reports it unreachable");
    shell.fill("servers-add-destination", "e2e-down");
    shell.fill("servers-add-label", "Down box");
    shell.click("servers-add");
    let (tested, d) = shell.wait(SETTLE, |d| {
        row(d, "e2e-down").is_some_and(|r| r["state"] == json!("unreachable"))
    });
    let file = saved(&config_dir);
    j.guard(
        "hosts.json holds it, and its row offers Retry",
        tested
            && destinations(&file) == ["e2e-down"]
            && file.hosts[0].label == "Down box"
            && row(&d, "e2e-down").is_some_and(|r| {
                r["detail"] == json!("e2e-down · Unreachable")
                    && r["actions"] == json!(["retry", "edit", "remove"])
            }),
        json!({ "row": row(&d, "e2e-down"), "hosts": destinations(&file) }),
    );
    let single_flight = shell.cx.update(|cx| {
        let hosts = shell.desktop.read(cx).navigation.read(cx).hosts.clone();
        hosts.update(cx, |h, cx| {
            let first = h.test(
                Host {
                    destination: "e2e-down".into(),
                    label: "Down box".into(),
                },
                cx,
            );
            let during_first = h.testing.clone();
            let second = h.test(
                Host {
                    destination: "e2e-second".into(),
                    label: "Second".into(),
                },
                cx,
            );
            first.detach();
            second.detach();
            (during_first, h.testing.clone())
        })
    });
    let _ = shell.wait(SETTLE, |d| hosts_model(d)["testing"].is_null());
    j.guard(
        "Hosts::test stays single-flight while a test is already running",
        single_flight.0.as_deref() == Some("e2e-down")
            && single_flight.1.as_deref() == Some("e2e-down"),
        json!({ "first": single_flight.0, "afterSecond": single_flight.1 }),
    );
    j.guard(
        "a host added twice is refused",
        {
            shell.fill("servers-add-destination", "e2e-down");
            servers(&shell.dump())["addError"]
                == json!("Another server already uses this destination.")
        },
        json!({}),
    );
    shell.fill("servers-add-destination", "e2e-two");
    shell.fill("servers-add-label", "");
    shell.click("servers-add");
    let (two, _) = shell.wait(SETTLE, |_| destinations(&saved(&config_dir)).len() == 2);
    j.guard(
        "a blank label takes the destination",
        two && saved(&config_dir).hosts[1]
            == Host {
                destination: "e2e-two".into(),
                label: "e2e-two".into(),
            },
        json!({ "hosts": destinations(&saved(&config_dir)) }),
    );

    j.step("edit a host, refusing a destination another host has");
    shell.click("server-edit:e2e-two");
    let d = shell.dump();
    let editing = servers(&d)["editing"] == json!("e2e-two");
    shell.clear_field();
    shell.type_text("e2e-down");
    let d = shell.dump();
    let dup = servers(&d)["editError"].clone();
    shell.click("server-save");
    let kept = destinations(&saved(&config_dir)) == ["e2e-down", "e2e-two"];
    shell.fill("server-edit-destination", "e2e-three");
    shell.click("server-save");
    let (renamed, d) = shell.wait(SETTLE, |d| servers(d)["editing"].is_null());
    j.guard(
        "the duplicate is refused in place; a fresh destination saves",
        editing
            && dup == json!("Another server already uses this destination.")
            && kept
            && renamed
            && destinations(&saved(&config_dir)) == ["e2e-down", "e2e-three"],
        json!({ "error": dup, "hosts": destinations(&saved(&config_dir)), "editing": servers(&d)["editing"] }),
    );

    j.step("remove a host behind a confirm");
    shell.click("server-remove:e2e-three");
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "servers-remove-title"));
    shell.key("escape");
    let d = shell.dump();
    j.guard(
        "Escape dismisses the confirm and keeps the host",
        opened
            && hosts_model(&d)["confirm"].is_null()
            && destinations(&saved(&config_dir)) == ["e2e-down", "e2e-three"],
        json!({ "confirm": hosts_model(&d)["confirm"] }),
    );
    shell.click("server-remove:e2e-three");
    let (_, d) = shell.wait(SETTLE, |d| painted(d, "servers-remove-title"));
    let asked = painted(&d, "servers-remove-title")
        && hosts_model(&d)["confirm"] == json!({ "kind": "remove", "destination": "e2e-three" });
    shell.click("servers-remove");
    let (gone, d) = shell.wait(SETTLE, |d| row(d, "e2e-three").is_none());
    j.guard(
        "Remove asks first, then forgets it",
        asked && gone && destinations(&saved(&config_dir)) == ["e2e-down"],
        json!({ "rows": servers(&d)["rows"].as_array().map(|r| r.len()) }),
    );

    j.step("switch servers from the status-bar menu");
    // As another client of this profile would have written it.
    let before = saved(&config_dir);
    let file = HostsFile {
        hosts: before
            .hosts
            .iter()
            .cloned()
            .chain(std::iter::once(Host {
                destination: "e2e-later".into(),
                label: "Later".into(),
            }))
            .collect(),
        ..before
    };
    hosts::save(&config_dir, &file).expect("write hosts.json");
    shell.click("status");
    let (_, d) = shell.wait(SETTLE, |d| painted(d, "server-menu:e2e-later"));
    let menu = painted(&d, "server-menu")
        && painted(&d, "server-menu:e2e-later")
        && painted(&d, "server-menu-manage");
    shell.click("server-menu:e2e-later");
    let (_, d) = shell.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    let confirm = painted(&d, "hosts-switch-title")
        && !painted(&d, "server-menu")
        && hosts_model(&d)["relaunched"] == json!(false);
    shell.click("hosts-switch");
    let (_, d) = shell.wait(SETTLE, |d| hosts_model(d)["relaunched"] == json!(true));
    let switched = saved(&config_dir);
    j.guard(
        "the menu lists the new host; confirming writes it active and relaunches",
        menu && confirm
            && switched.active.as_deref() == Some("e2e-later")
            && hosts_model(&d)["relaunched"] == json!(true),
        json!({
            "menu": menu,
            "confirm": confirm,
            "active": switched.active,
            "relaunched": hosts_model(&d)["relaunched"],
        }),
    );

    j.step("a failed write keeps what was typed");
    std::fs::remove_file(config_dir.join("hosts.json")).expect("remove hosts.json");
    std::fs::create_dir(config_dir.join("hosts.json")).expect("block hosts.json");
    shell.fill("servers-add-destination", "e2e-blocked");
    shell.click("servers-add");
    let (failed, d) = shell.wait(SETTLE, |d| painted(d, "servers-save-error"));
    j.guard(
        "the page shows the error, keeps the draft, and does not list the host",
        failed && row(&d, "e2e-blocked").is_none() && servers(&d)["draft"] == json!("e2e-blocked"),
        json!({ "error": hosts_model(&d)["saveError"].is_string() }),
    );
    std::fs::remove_dir(config_dir.join("hosts.json")).expect("unblock hosts.json");
    shell.quit();

    j.step("a launch that never connects blocks behind the server dialog");
    let gone = Host {
        destination: "e2e-gone".into(),
        label: "Gone".into(),
    };
    let blocked_config = sandbox.root.join("unreachable").join("config");
    std::fs::create_dir_all(&blocked_config).expect("create the profile");
    let seeded = HostsFile {
        hosts: vec![gone.clone()],
        active: Some(gone.destination.clone()),
        local_profile: None,
    };
    hosts::save(&blocked_config, &seeded).expect("seed hosts.json");
    let mut blocked = Shell::open_as(&io, &sandbox, "unreachable", |config| Config {
        ssh: Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        target: hosts::target(&config.paths.config),
        ..config
    });
    let (stopped, d) = blocked.wait(SETTLE, |d| d["connection"]["state"] == json!("blocked"));
    j.guard(
        "it names the host and why, offers Relaunch, and nothing to sign in to",
        stopped
            && painted(&d, "hosts-dialog")
            && painted(&d, "hosts-message")
            && painted(&d, "hosts-relaunch")
            && !painted(&d, "hosts-sign-in")
            && !painted(&d, "hosts-dialog-close")
            && hosts_model(&d)["link"]["code"] == json!("remote_unreachable"),
        json!({ "link": hosts_model(&d)["link"], "blocking": hosts_model(&d)["blocking"] }),
    );
    let reached = blocked.click("status");
    blocked.key("escape");
    let (_, chord) = blocked.chord("nav.settings");
    let d = blocked.dump();
    j.guard(
        "the shell behind it takes no clicks or chords, and Escape cannot close it",
        !reached
            && !painted(&d, "status-popover")
            && painted(&d, "hosts-dialog")
            && !chord
            && page(&d) != "settings",
        json!({ "page": page(&d), "chord": chord }),
    );

    j.step("the dialog's list adds and removes hosts in place");
    blocked.click("hosts-add");
    blocked.fill("hosts-add-label", "Spare");
    blocked.fill("hosts-add-destination", "e2e-spare");
    blocked.key("enter");
    let (added, _) = blocked.wait(SETTLE, |_| destinations(&saved(&blocked_config)).len() == 2);
    blocked.click("host-more:e2e-spare");
    blocked.click("host-menu-remove");
    let (removed, d) = blocked.wait(SETTLE, |_| destinations(&saved(&blocked_config)).len() == 1);
    j.guard(
        "a host added from the + lands in hosts.json; its menu's Remove takes it out",
        added && removed && saved(&blocked_config).active.as_deref() == Some("e2e-gone"),
        json!({ "hosts": destinations(&saved(&blocked_config)), "list": d["hosts"]["layer"]["list"]["draft"] }),
    );

    j.step("Use this machine switches back behind a confirm");
    blocked.click("hosts-use-local");
    let (_, d) = blocked.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    let asked = painted(&d, "hosts-switch-title");
    blocked.click("hosts-switch");
    let (_, d) = blocked.wait(SETTLE, |d| hosts_model(d)["relaunched"] == json!(true));
    let file = saved(&blocked_config);
    j.guard(
        "confirming clears the active host, keeps the list, and relaunches",
        asked
            && file.active.is_none()
            && destinations(&file) == ["e2e-gone"]
            && hosts_model(&d)["relaunched"] == json!(true),
        json!({ "active": file.active, "relaunched": hosts_model(&d)["relaunched"] }),
    );
    blocked.quit();

    j.step("two clients merge adds, edits, removals and switches instead of overwriting");
    let shared_config = sandbox.root.join("shared-hosts").join("config");
    std::fs::create_dir_all(&shared_config).expect("create shared hosts profile");
    let initial = HostsFile {
        hosts: vec![
            Host {
                destination: "e2e-keep".into(),
                label: "Keep".into(),
            },
            Host {
                destination: "e2e-drop".into(),
                label: "Drop".into(),
            },
        ],
        active: None,
        local_profile: None,
    };
    hosts::save(&shared_config, &initial).expect("seed shared hosts.json");
    let open_shared = |name: &str| {
        let shared = shared_config.clone();
        let mut s = Shell::open_as(&io, &sandbox, name, |config| Config {
            paths: AppPaths {
                config: shared,
                ..config.paths
            },
            ssh: Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
            ..config
        });
        s.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
        s.chord("nav.settings");
        s.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
        s.click("quick-settings:link:servers");
        s.wait(SETTLE, |d| {
            painted(d, "servers-page") && row(d, "e2e-keep").is_some()
        });
        s
    };
    let mut client_a = open_shared("a");
    let mut client_b = open_shared("b");

    client_b.fill("servers-add-destination", "e2e-from-b");
    client_b.fill("servers-add-label", "From B");
    client_b.click("servers-add");
    let (b_added, _) = client_b.wait(SETTLE, |_| {
        destinations(&saved(&shared_config)).contains(&"e2e-from-b".to_string())
    });

    client_a.fill("servers-add-destination", "e2e-from-a");
    client_a.fill("servers-add-label", "From A");
    client_a.click("servers-add");
    let (a_added, d_a) = client_a.wait(SETTLE, |d| {
        row(d, "e2e-from-a").is_some() && row(d, "e2e-from-b").is_some()
    });
    let after_adds = saved(&shared_config);
    j.guard(
        "saving an add in one client keeps the server another client added",
        b_added
            && a_added
            && destinations(&after_adds) == ["e2e-keep", "e2e-drop", "e2e-from-b", "e2e-from-a"]
            && row(&d_a, "e2e-from-b").is_some(),
        json!({ "hosts": destinations(&after_adds) }),
    );

    client_b.click("server-remove:e2e-drop");
    client_b.wait(SETTLE, |d| painted(d, "servers-remove-title"));
    client_b.click("servers-remove");
    let (b_removed, _) = client_b.wait(SETTLE, |_| {
        !destinations(&saved(&shared_config)).contains(&"e2e-drop".to_string())
    });

    client_a.click("server-edit:e2e-keep");
    client_a.fill("server-edit-label", "Keep A");
    client_a.click("server-save");
    let (a_edited, _) = client_a.wait(SETTLE, |d| servers(d)["editing"].is_null());
    let after_edit_a = saved(&shared_config);
    let label_a = after_edit_a
        .hosts
        .iter()
        .find(|h| h.destination == "e2e-keep")
        .map(|h| h.label.clone());
    j.guard(
        "a server one client removed does not come back when another client saves an edit",
        b_removed
            && a_edited
            && label_a.as_deref() == Some("Keep A")
            && destinations(&after_edit_a) == ["e2e-keep", "e2e-from-b", "e2e-from-a"],
        json!({ "hosts": destinations(&after_edit_a), "keepLabel": label_a }),
    );

    client_b.click("server-edit:e2e-keep");
    client_b.fill("server-edit-label", "Keep B");
    client_b.click("server-save");
    let (b_edited, _) = client_b.wait(SETTLE, |d| servers(d)["editing"].is_null());
    let after_edit_b = saved(&shared_config);
    let label_b = after_edit_b
        .hosts
        .iter()
        .find(|h| h.destination == "e2e-keep")
        .map(|h| h.label.clone());
    j.guard(
        "two clients editing the same server: the last one wins",
        b_edited
            && label_b.as_deref() == Some("Keep B")
            && destinations(&after_edit_b) == ["e2e-keep", "e2e-from-b", "e2e-from-a"],
        json!({ "hosts": destinations(&after_edit_b), "keepLabel": label_b }),
    );

    client_b.fill("servers-add-destination", "e2e-brand-new");
    client_b.fill("servers-add-label", "Brand New");
    client_b.click("servers-add");
    let (new_added, _) = client_b.wait(SETTLE, |_| {
        destinations(&saved(&shared_config)).contains(&"e2e-brand-new".to_string())
    });

    client_a.click("server-default:e2e-keep");
    client_a.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    client_a.click("hosts-switch");
    let (switched_a, _) = client_a.wait(SETTLE, |d| hosts_model(d)["relaunched"] == json!(true));
    let after_switch = saved(&shared_config);
    j.guard(
        "switching active server keeps hosts added by another client",
        new_added
            && switched_a
            && after_switch.active.as_deref() == Some("e2e-keep")
            && destinations(&after_switch)
                == ["e2e-keep", "e2e-from-b", "e2e-from-a", "e2e-brand-new"],
        json!({ "active": after_switch.active, "hosts": destinations(&after_switch) }),
    );

    client_a.quit();
    client_b.quit();

    j.step("a reload asked for during a save runs once the save finishes");
    let mut deferred = open_shared("r");
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(shared_config.join("hosts.json.lock"))
        .expect("open hosts.json.lock");
    lock_file.lock().expect("hold hosts.json.lock");
    deferred.fill("servers-add-destination", "e2e-during-lock");
    deferred.fill("servers-add-label", "During Lock");
    deferred.click("servers-add");
    let (optimistic, _) = deferred.wait(SETTLE, |d| row(d, "e2e-during-lock").is_some());
    let still_blocked_on_disk = !std::fs::read_to_string(shared_config.join("hosts.json"))
        .unwrap_or_default()
        .contains("e2e-during-lock");
    deferred.click("status");
    let (menu_opened, _) = deferred.wait(SETTLE, |d| painted(d, "server-menu"));
    let mut on_disk: HostsFile = serde_json::from_slice(
        &std::fs::read(shared_config.join("hosts.json")).expect("read locked hosts.json"),
    )
    .expect("parse locked hosts.json");
    hosts::apply(
        &mut on_disk,
        &HostsChange::Add(Host {
            destination: "e2e-while-locked".into(),
            label: "While Locked".into(),
        }),
    );
    let staged = shared_config.join("hosts.json.peer.tmp");
    std::fs::write(
        &staged,
        serde_json::to_string_pretty(&on_disk).expect("serialize locked hosts.json"),
    )
    .expect("write staged hosts.json");
    std::fs::rename(&staged, shared_config.join("hosts.json")).expect("replace locked hosts.json");
    drop(lock_file);
    let (reloaded_in_menu, _) = deferred.wait(SETTLE, |d| {
        painted(d, "server-menu:e2e-during-lock")
            && painted(d, "server-menu:e2e-while-locked")
            && painted(d, "server-menu:e2e-brand-new")
    });
    let after_unlock = saved(&shared_config);
    j.guard(
        "opening the server menu mid-save reloads once the save lands and shows the merged list",
        optimistic
            && still_blocked_on_disk
            && menu_opened
            && reloaded_in_menu
            && destinations(&after_unlock).contains(&"e2e-during-lock".to_string())
            && destinations(&after_unlock).contains(&"e2e-while-locked".to_string())
            && destinations(&after_unlock).contains(&"e2e-brand-new".to_string()),
        json!({
            "optimistic": optimistic,
            "stillBlockedOnDisk": still_blocked_on_disk,
            "reloadedInMenu": reloaded_in_menu,
            "hosts": destinations(&after_unlock),
        }),
    );
    deferred.quit();

    j.step("simultaneous saves never drop a server or leave hosts.json half-written");
    let race_config = sandbox.root.join("race-hosts").join("config");
    std::fs::create_dir_all(&race_config).expect("create race profile");
    std::fs::write(
        race_config.join("hosts.json"),
        serde_json::to_string_pretty(&json!({
            "hosts": [
                { "destination": "e2e-base", "label": "Base" },
                { "destination": "e2e-removed-by-peer", "label": "Removed" },
                { "destination": "e2e-contested", "label": "Initial" }
            ],
            "active": null,
            "localProfile": null,
            "customKey": "keep-me"
        }))
        .expect("serialize seed"),
    )
    .expect("seed race hosts.json");

    let writers = 8usize;
    let barrier = Arc::new(Barrier::new(writers + 1));
    let done = Arc::new(AtomicBool::new(false));
    let reader_dir = race_config.clone();
    let reader_barrier = Arc::clone(&barrier);
    let reader_done = Arc::clone(&done);
    let reader = std::thread::spawn(move || {
        reader_barrier.wait();
        let path = reader_dir.join("hosts.json");
        let mut reads = 0usize;
        let mut corrupt = 0usize;
        while !reader_done.load(Ordering::Relaxed) || reads == 0 {
            if let Ok(bytes) = std::fs::read(&path) {
                reads += 1;
                if serde_json::from_slice::<Value>(&bytes).is_err() {
                    corrupt += 1;
                }
            }
            let _ = hosts::load(&reader_dir);
        }
        (reads, corrupt)
    });

    let handles: Vec<_> = (0..writers)
        .map(|idx| {
            let dir = race_config.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                match idx {
                    0..=5 => {
                        let dest = format!("e2e-worker-{idx}");
                        hosts::update(
                            &dir,
                            &HostsChange::Add(Host {
                                destination: dest.clone(),
                                label: format!("Worker {idx}"),
                            }),
                        )
                        .expect("concurrent add");
                        hosts::update(
                            &dir,
                            &HostsChange::Edit {
                                destination: "e2e-contested".into(),
                                host: Host {
                                    destination: "e2e-contested".into(),
                                    label: format!("Edited by {idx}"),
                                },
                            },
                        )
                        .expect("concurrent edit");
                    }
                    6 => {
                        hosts::update(&dir, &HostsChange::Remove("e2e-removed-by-peer".into()))
                            .expect("concurrent remove");
                    }
                    _ => {
                        hosts::update(
                            &dir,
                            &HostsChange::Switch {
                                active: Some("e2e-base".into()),
                                local_profile: None,
                            },
                        )
                        .expect("concurrent switch");
                    }
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("writer finished");
    }
    done.store(true, Ordering::Relaxed);
    let (raw_reads, corrupt_reads) = reader.join().expect("reader finished");
    let final_raw: Value = serde_json::from_slice(
        &std::fs::read(race_config.join("hosts.json")).expect("read final hosts.json"),
    )
    .expect("parse final hosts.json");
    let final_file = saved(&race_config);
    let mut final_dests = destinations(&final_file);
    final_dests.sort();
    let expected_dests = [
        "e2e-base",
        "e2e-contested",
        "e2e-worker-0",
        "e2e-worker-1",
        "e2e-worker-2",
        "e2e-worker-3",
        "e2e-worker-4",
        "e2e-worker-5",
    ];
    let leftover_tmps = std::fs::read_dir(&race_config)
        .expect("list race config dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    j.guard(
        "every concurrent add survives, removal stays gone, unknown keys survive, and reads never see a partial write",
        final_dests == expected_dests
            && final_file.active.as_deref() == Some("e2e-base")
            && final_raw["customKey"] == json!("keep-me")
            && corrupt_reads == 0
            && leftover_tmps == 0,
        json!({
            "hosts": final_dests,
            "active": final_file.active,
            "customKey": final_raw["customKey"],
            "corruptReads": corrupt_reads,
            "hadRawReads": raw_reads > 0,
            "leftoverTmps": leftover_tmps,
        }),
    );

    j.step("failed HostList saves stay retryable without losing edits or blocking re-add");
    let retry_config = sandbox.root.join("d").join("config");
    std::fs::create_dir_all(&retry_config).expect("create retry profile");
    let retry_seed = HostsFile {
        hosts: vec![Host {
            destination: "e2e-one".into(),
            label: "One".into(),
        }],
        active: Some("e2e-one".into()),
        local_profile: None,
    };
    hosts::save(&retry_config, &retry_seed).expect("seed retry hosts.json");
    let mut retry = Shell::open_as(&io, &sandbox, "d", |config| Config {
        ssh: Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        target: hosts::target(&config.paths.config),
        ..config
    });
    retry.wait(SETTLE, |d| painted(d, "hosts-dialog"));
    retry.set_active(true);

    let hosts_file_path = retry_config.join("hosts.json");
    let snapshot_before_add = std::fs::read(&hosts_file_path).expect("read retry hosts.json");
    std::fs::remove_file(&hosts_file_path).expect("remove retry hosts.json");
    std::fs::create_dir(&hosts_file_path).expect("block retry hosts.json");

    retry.click("hosts-add");
    retry.fill("hosts-add-label", "Retry Add");
    retry.fill("hosts-add-destination", "e2e-retry-add");
    retry.key("enter");
    let (add_failed, d_add_fail) = retry.wait(SETTLE, |d| painted(d, "hosts-save-error"));
    let add_kept_readdable = d_add_fail["hosts"]["layer"]["list"]["adding"] == json!(true)
        && d_add_fail["hosts"]["layer"]["list"]["addError"].is_null()
        && d_add_fail["hosts"]["layer"]["list"]["draft"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1);

    std::fs::remove_dir(&hosts_file_path).expect("unblock retry hosts.json");
    std::fs::write(&hosts_file_path, &snapshot_before_add).expect("restore retry hosts.json");
    retry.click("hosts-add-confirm");
    let (add_retried, _) = retry.wait(SETTLE, |_| {
        destinations(&saved(&retry_config)) == ["e2e-one", "e2e-retry-add"]
    });
    j.guard(
        "a failed Add in HostList does not trap the row in draft and succeeds on retry",
        add_failed && add_kept_readdable && add_retried,
        json!({
            "addFailed": add_failed,
            "keptReaddable": add_kept_readdable,
            "retried": add_retried,
            "hosts": destinations(&saved(&retry_config)),
        }),
    );

    let snapshot_before_edit = std::fs::read(&hosts_file_path).expect("read retry hosts.json");
    std::fs::remove_file(&hosts_file_path).expect("remove retry hosts.json");
    std::fs::create_dir(&hosts_file_path).expect("block retry hosts.json");

    retry.click("host-more:e2e-retry-add");
    retry.click("host-menu-edit");
    retry.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([1])
    });
    retry.clear_field();
    retry.type_text("Edited");
    retry.key("tab");
    let (blur_failed, _) = retry.wait(SETTLE, |d| painted(d, "hosts-save-error"));
    retry.clear_field();
    retry.type_text("e2e-renamed");
    retry.click("host-done:e2e-renamed");
    let (done_still_open, d_edit_fail) = retry.wait(SETTLE, |d| {
        painted(d, "hosts-save-error") && d["hosts"]["layer"]["list"]["editing"] == json!([1])
    });
    let kept_renamed_draft = d_edit_fail["hosts"]["layer"]["list"]["draft"][1]
        == json!({ "label": "Edited", "destination": "e2e-renamed" });

    std::fs::remove_dir(&hosts_file_path).expect("unblock retry hosts.json");
    std::fs::write(&hosts_file_path, &snapshot_before_edit).expect("restore retry hosts.json");
    retry.click("host-done:e2e-renamed");
    let (edit_retried, _) = retry.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([])
            && destinations(&saved(&retry_config)) == ["e2e-one", "e2e-renamed"]
    });
    let renamed_host = saved(&retry_config)
        .hosts
        .into_iter()
        .find(|h| h.destination == "e2e-renamed");
    j.guard(
        "a failed destination edit keeps the editor open and reaches disk on retry",
        blur_failed
            && done_still_open
            && kept_renamed_draft
            && edit_retried
            && renamed_host
                == Some(Host {
                    destination: "e2e-renamed".into(),
                    label: "Edited".into(),
                }),
        json!({
            "blurFailed": blur_failed,
            "keptDraft": kept_renamed_draft,
            "retried": edit_retried,
            "hosts": destinations(&saved(&retry_config)),
        }),
    );

    let snapshot_before_queued = std::fs::read(&hosts_file_path).expect("read retry hosts.json");
    std::fs::remove_file(&hosts_file_path).expect("remove retry hosts.json");
    std::fs::create_dir(&hosts_file_path).expect("block retry hosts.json");
    let retry_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(retry_config.join("hosts.json.lock"))
        .expect("open retry hosts.json.lock");
    retry_lock.lock().expect("hold retry hosts.json.lock");

    retry.click("host-more:e2e-renamed");
    retry.click("host-menu-edit");
    retry.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([1])
    });
    retry.clear_field();
    retry.type_text("Queued First");
    retry.key("tab");
    retry.clear_field();
    retry.type_text("e2e-queued-1");
    retry.click("host-done:e2e-queued-1");
    drop(retry_lock);
    let (queued_failed, d_queued_fail) = retry.wait(SETTLE, |d| {
        painted(d, "hosts-save-error") && d["hosts"]["layer"]["list"]["editing"] == json!([1])
    });
    let kept_queued_draft = d_queued_fail["hosts"]["layer"]["list"]["draft"][1]
        == json!({ "label": "Queued First", "destination": "e2e-queued-1" });

    std::fs::remove_dir(&hosts_file_path).expect("unblock retry hosts.json");
    std::fs::write(&hosts_file_path, &snapshot_before_queued).expect("restore retry hosts.json");
    retry.clear_field();
    retry.type_text("e2e-queued-2");
    retry.click("host-done:e2e-queued-2");
    let (queued_retried, _) = retry.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([])
            && destinations(&saved(&retry_config)) == ["e2e-one", "e2e-queued-2"]
    });
    j.guard(
        "two edits queued back to back on one row where the first fails still land on retry",
        queued_failed && kept_queued_draft && queued_retried,
        json!({
            "queuedFailed": queued_failed,
            "keptDraft": kept_queued_draft,
            "retried": queued_retried,
            "hosts": destinations(&saved(&retry_config)),
        }),
    );
    retry.quit();

    j.step("confirming a switch to a server removed by another client does not relaunch");
    let sw_config = sandbox.root.join("s").join("config");
    std::fs::create_dir_all(&sw_config).expect("create switch-removed profile");
    hosts::save(
        &sw_config,
        &HostsFile {
            hosts: vec![
                Host {
                    destination: "e2e-stay".into(),
                    label: "Stay".into(),
                },
                Host {
                    destination: "e2e-vanish".into(),
                    label: "Vanish".into(),
                },
            ],
            active: None,
            local_profile: None,
        },
    )
    .expect("seed switch-removed hosts.json");
    let mut sw = Shell::open_as(&io, &sandbox, "s", |config| Config {
        ssh: Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        ..config
    });
    sw.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    sw.chord("nav.settings");
    sw.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
    sw.click("quick-settings:link:servers");
    sw.wait(SETTLE, |d| {
        painted(d, "servers-page") && row(d, "e2e-vanish").is_some()
    });
    sw.click("server-default:e2e-vanish");
    sw.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    hosts::update(&sw_config, &HostsChange::Remove("e2e-vanish".into()))
        .expect("peer removes e2e-vanish");
    sw.click("hosts-switch");
    let (sw_settled, d_sw) = sw.wait(SETTLE, |d| {
        row(d, "e2e-vanish").is_none()
            && (painted(d, "servers-save-error") || hosts_model(d)["relaunched"] == json!(true))
    });
    let after_sw = saved(&sw_config);
    let sw_error = hosts_model(&d_sw)["saveError"].as_str().map(str::to_string);
    j.guard(
        "confirm_switch keeps the window, shows an error, and leaves the removed server gone",
        sw_settled
            && painted(&d_sw, "servers-save-error")
            && hosts_model(&d_sw)["relaunched"] == json!(false)
            && sw_error
                .as_deref()
                .is_some_and(|m| m.contains("no longer in the server list"))
            && after_sw.active.is_none()
            && destinations(&after_sw) == ["e2e-stay"],
        json!({
            "relaunched": hosts_model(&d_sw)["relaunched"],
            "saveError": sw_error,
            "active": after_sw.active,
            "hosts": destinations(&after_sw),
        }),
    );
    sw.quit();

    j.finish();
}
