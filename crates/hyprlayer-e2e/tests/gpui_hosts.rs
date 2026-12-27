//! The hosts surfaces on every platform, with an ssh that reaches nothing: the Servers page adds,
//! validates, tests, edits and removes hosts in `hosts.json`; the status-bar menu switches behind
//! a confirm; a failed write keeps the draft; and a launch that never connects blocks behind the
//! server dialog. Needs `--features gpui`.

use std::path::{Path, PathBuf};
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

fn change(config: &Path, change: &HostsChange) -> std::io::Result<hosts::Updated> {
    hosts::update(config, change, &HostsFile::default())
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
    let (gone, d) = shell.wait(SETTLE, |d| {
        row(d, "e2e-three").is_none() && destinations(&saved(&config_dir)) == ["e2e-down"]
    });
    j.guard(
        "Remove asks first, then forgets it",
        asked && gone,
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
    let (failed, d) = shell.wait(SETTLE, |d| painted(d, "servers-add-error"));
    j.guard(
        "the page shows the error, keeps the draft, and does not list the host",
        failed && row(&d, "e2e-blocked").is_none() && servers(&d)["draft"] == json!("e2e-blocked"),
        json!({ "error": servers(&d)["addError"].is_string() }),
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
    )
    .expect("add a server");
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
                        change(
                            &dir,
                            &HostsChange::Add(Host {
                                destination: dest.clone(),
                                label: format!("Worker {idx}"),
                            }),
                        )
                        .expect("concurrent add");
                        change(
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
                        change(&dir, &HostsChange::Remove("e2e-removed-by-peer".into()))
                            .expect("concurrent remove");
                    }
                    _ => {
                        change(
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
    let (add_failed, d_add_fail) = retry.wait(SETTLE, |d| painted(d, "hosts-add-error"));
    let add_kept_readdable = d_add_fail["hosts"]["layer"]["list"]["adding"] == json!(true)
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
    let (blur_failed, _) = retry.wait(SETTLE, |d| painted(d, "host-row-error:1"));
    retry.clear_field();
    retry.type_text("e2e-renamed");
    retry.click("host-done:e2e-renamed");
    let (done_still_open, d_edit_fail) = retry.wait(SETTLE, |d| {
        painted(d, "host-row-error:1") && d["hosts"]["layer"]["list"]["editing"] == json!([1])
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
        painted(d, "host-row-error:1") && d["hosts"]["layer"]["list"]["editing"] == json!([1])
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
    change(&sw_config, &HostsChange::Remove("e2e-vanish".into())).expect("peer removes e2e-vanish");
    sw.click("hosts-switch");
    let (sw_settled, d_sw) = sw.wait(SETTLE, |d| {
        row(d, "e2e-vanish").is_none()
            && (painted(d, "toast:card") || hosts_model(d)["relaunched"] == json!(true))
    });
    let after_sw = saved(&sw_config);
    j.guard(
        "confirm_switch keeps the window, shows an error, and leaves the removed server gone",
        sw_settled
            && hosts_model(&d_sw)["relaunched"] == json!(false)
            && toast(&d_sw) == "Vanish is no longer in the server list."
            && after_sw.active.is_none()
            && destinations(&after_sw) == ["e2e-stay"],
        json!({
            "relaunched": hosts_model(&d_sw)["relaunched"],
            "toast": toast(&d_sw),
            "active": after_sw.active,
            "hosts": destinations(&after_sw),
        }),
    );
    sw.quit();

    edits_to_servers_another_window_changed(&mut j, &io, &sandbox);
    a_damaged_or_deleted_file(&mut j, &io, &sandbox);
    edits_that_outlive_other_saves(&mut j, &io, &sandbox);
    typing_while_a_save_is_under_way(&mut j, &io, &sandbox);
    a_switch_from_the_status_bar(&mut j, &io, &sandbox);
    a_launch_while_the_lock_is_held(&mut j, &io, &sandbox);
    edits_when_the_dialog_closes(&mut j, &io);
    edits_when_the_server_changes(&mut j, &io, &sandbox);

    j.finish();
}

const GRACE: Duration = Duration::from_millis(500);

struct Profile<'a> {
    io: &'a Io,
    sandbox: &'a Sandbox,
    name: &'a str,
    dir: PathBuf,
}

impl<'a> Profile<'a> {
    fn seed(
        io: &'a Io,
        sandbox: &'a Sandbox,
        name: &'a str,
        hosts: &[(&str, &str)],
        active: Option<&str>,
    ) -> Self {
        let dir = sandbox.root.join(name).join("config");
        std::fs::create_dir_all(&dir).expect("create the profile");
        let file = HostsFile {
            hosts: hosts.iter().map(|(d, l)| host(d, l)).collect(),
            active: active.map(str::to_string),
            local_profile: None,
        };
        hosts::save(&dir, &file).expect("seed hosts.json");
        Self {
            io,
            sandbox,
            name,
            dir,
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("hosts.json")
    }

    fn open(&self) -> Shell {
        let mut shell = Shell::open_as(self.io, self.sandbox, self.name, |config| Config {
            ssh: Ssh::new(unreachable_ssh(
                self.sandbox,
                env!("CARGO_BIN_EXE_fake-ssh"),
            )),
            ..config
        });
        shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
        shell
    }

    fn open_page(&self) -> Shell {
        let mut shell = self.open();
        shell.chord("nav.settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
        shell.click("quick-settings:link:servers");
        shell.wait(SETTLE, |d| {
            painted(d, "servers-page") && row(d, "e2e-one").is_some()
        });
        shell
    }

    fn open_dialog(&self) -> Shell {
        let mut shell = Shell::open_as(self.io, self.sandbox, self.name, |config| Config {
            ssh: Ssh::new(unreachable_ssh(
                self.sandbox,
                env!("CARGO_BIN_EXE_fake-ssh"),
            )),
            target: hosts::target(&config.paths.config),
            ..config
        });
        shell.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
        shell.set_active(true);
        shell
    }

    fn peer(&self, change: impl FnOnce(&mut Vec<Host>)) {
        let mut file = hosts::load(&self.dir);
        change(&mut file.hosts);
        hosts::save(&self.dir, &file).expect("another window saves");
    }

    fn listed(&self) -> Vec<String> {
        saved(&self.dir)
            .hosts
            .iter()
            .map(|h| format!("{}={}", h.destination, h.label))
            .collect()
    }

    fn block(&self) -> Vec<u8> {
        let kept = std::fs::read(self.file()).expect("read hosts.json");
        std::fs::remove_file(self.file()).expect("remove hosts.json");
        std::fs::create_dir(self.file()).expect("block hosts.json");
        kept
    }

    fn unblock(&self, kept: &[u8]) {
        std::fs::remove_dir(self.file()).expect("unblock hosts.json");
        std::fs::write(self.file(), kept).expect("restore hosts.json");
    }

    fn hold_lock(&self) -> std::fs::File {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("hosts.json.lock"))
            .expect("open hosts.json.lock");
        lock.lock().expect("hold hosts.json.lock");
        lock
    }

    fn damaged_copies(&self) -> Vec<Vec<u8>> {
        std::fs::read_dir(&self.dir)
            .expect("list the profile")
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("hosts.json.damaged")
            })
            .filter_map(|e| std::fs::read(e.path()).ok())
            .collect()
    }
}

fn host(destination: &str, label: &str) -> Host {
    Host {
        destination: destination.into(),
        label: label.into(),
    }
}

fn edit_error(d: &Value) -> Value {
    servers(d)["editError"].clone()
}

fn row_error(d: &Value) -> Value {
    list(d)["rowErrors"][0]["error"].clone()
}

fn toast(d: &Value) -> &str {
    d["shell"]["toast"]["message"].as_str().unwrap_or_default()
}

fn edit_in_dialog(shell: &mut Shell, destination: &str) {
    shell.click(&format!("host-more:{destination}"));
    shell.click("host-menu-edit");
    let done = format!("host-done:{destination}");
    shell.wait(SETTLE, |d| painted(d, &done));
}

fn retype(shell: &mut Shell, text: &str) {
    shell.clear_field();
    shell.type_text(text);
}

fn edits_to_servers_another_window_changed(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("an edit to a server another window removed or moved is kept and explained");
    let three = [
        ("e2e-one", "One"),
        ("e2e-two", "Two"),
        ("e2e-three", "Three"),
    ];
    let p = Profile::seed(io, sandbox, "v", &three, None);
    let mut page = p.open_page();
    page.click("server-edit:e2e-two");
    page.fill("server-edit-label", "Two typed");
    p.peer(|hosts| hosts.retain(|h| h.destination != "e2e-two"));
    page.click("server-save");
    let (_, d) = page.wait(SETTLE, |d| painted(d, "server-edit-error"));
    let (open, error, removed) = (painted(&d, "server-edit-label"), edit_error(&d), p.listed());
    p.peer(|hosts| hosts.push(host("e2e-two", "Two")));
    page.click("server-save");
    let (landed, _) = page.wait(SETTLE, |d| {
        p.listed() == ["e2e-one=One", "e2e-three=Three", "e2e-two=Two typed"]
            && !painted(d, "server-edit-label")
    });
    j.guard(
        "the Servers page keeps the editor and says the server is gone; the typed text lands once it is back",
        open && error == json!("Two is no longer in the server list.")
            && removed == ["e2e-one=One", "e2e-three=Three"]
            && landed,
        json!({ "editorOpen": open, "error": error, "whileGone": removed, "landed": landed }),
    );

    page.click("server-edit:e2e-three");
    page.fill("server-edit-label", "Three typed");
    p.peer(|hosts| hosts[1].destination = "e2e-moved".into());
    page.click("server-save");
    let (_, d) = page.wait(SETTLE, |d| painted(d, "server-edit-error"));
    let (open, error) = (painted(&d, "server-edit-label"), edit_error(&d));
    let moved = p.listed();
    page.click("server-cancel");
    let (closed, _) = page.wait(SETTLE, |d| {
        !painted(d, "server-edit-label") && row(d, "e2e-moved").is_some()
    });
    j.guard(
        "one whose address another window changed is kept too, and Cancel closes it",
        open && error == json!("Three is no longer in the server list.")
            && moved == ["e2e-one=One", "e2e-moved=Three", "e2e-two=Two typed"]
            && closed,
        json!({ "editorOpen": open, "error": error, "hosts": moved, "closed": closed }),
    );

    page.click("server-edit:e2e-one");
    page.fill("server-edit-destination", "e2e-new");
    p.peer(|hosts| hosts.push(host("e2e-new", "Added elsewhere")));
    page.click("server-save");
    let (_, d) = page.wait(SETTLE, |d| painted(d, "server-edit-error"));
    let (open, error) = (painted(&d, "server-edit-destination"), edit_error(&d));
    let hosts = p.listed();
    j.guard(
        "an address another window just added is refused, and both servers stay",
        open && error == json!("Another server already uses this destination.")
            && toast(&d) == "e2e-new is already in the server list."
            && hosts
                == [
                    "e2e-one=One",
                    "e2e-moved=Three",
                    "e2e-two=Two typed",
                    "e2e-new=Added elsewhere",
                ],
        json!({ "editorOpen": open, "error": error, "toast": toast(&d), "hosts": hosts }),
    );
    page.quit();

    let p = Profile::seed(io, sandbox, "w", &three, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    edit_in_dialog(&mut dialog, "e2e-two");
    retype(&mut dialog, "Two typed");
    p.peer(|hosts| hosts.retain(|h| h.destination != "e2e-two"));
    dialog.key("enter");
    let (_, d) = dialog.wait(SETTLE, |d| row_error(d).is_string());
    let (open, error) = (painted(&d, "host-done:e2e-two"), row_error(&d));
    p.peer(|hosts| hosts.push(host("e2e-two", "Two")));
    dialog.click("host-done:e2e-two");
    let (landed, _) = dialog.wait(SETTLE, |d| {
        p.listed() == ["e2e-one=One", "e2e-three=Three", "e2e-two=Two typed"]
            && !painted(d, "host-done:e2e-two")
    });
    j.guard(
        "the server dialog does the same",
        open && error == json!("Two is no longer in the server list.") && landed,
        json!({ "editorOpen": open, "error": error, "landed": landed }),
    );
    dialog.quit();
}

fn a_damaged_or_deleted_file(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("a hosts.json damaged or deleted while the list is open costs no server");
    let two = [("e2e-one", "One"), ("e2e-two", "Two")];
    let p = Profile::seed(io, sandbox, "x", &two, None);
    let mut page = p.open_page();
    let cases: [(&str, Option<&str>); 3] = [
        (
            "cut short",
            Some(r#"{"hosts": [{"destination": "e2e-one","#),
        ),
        ("wrong shape", Some(r#"{"hosts": 5, "future": 7}"#)),
        ("deleted", None),
    ];
    let mut expected = p.listed();
    for (i, (case, contents)) in cases.into_iter().enumerate() {
        for reread in [false, true] {
            match contents {
                Some(text) => std::fs::write(p.file(), text).expect("damage hosts.json"),
                None => std::fs::remove_file(p.file()).expect("delete hosts.json"),
            }
            if reread {
                page.click("status");
                page.wait(SETTLE, |d| painted(d, "server-menu"));
                page.wait(GRACE, |_| false);
                page.click("status");
                page.wait(SETTLE, |d| !painted(d, "server-menu"));
            }
            let still_shown = row(&page.dump(), "e2e-one").is_some();
            let added = format!("e2e-{i}-{}", if reread { "reread" } else { "saved" });
            page.fill("servers-add-destination", &added);
            page.click("servers-add");
            expected.push(format!("{added}={added}"));
            let (kept, _) = page.wait(SETTLE, |_| p.listed() == expected);
            let copied =
                contents.is_none_or(|text| p.damaged_copies().iter().any(|c| c == text.as_bytes()));
            let title = match contents {
                Some(_) => "hosts.json was damaged.",
                None => "hosts.json was missing.",
            };
            let (said, d) = page.wait(if copied { SETTLE } else { GRACE }, |d| {
                painted(d, "toast:card") && toast(d) == title
            });
            let warned = d["shell"]["toast"]["body"].as_str().is_some_and(|b| {
                b.starts_with("The list was put back as this window last read it")
            });
            page.click("toast:dismiss");
            let when = if reread {
                "read again, then saved"
            } else {
                "saved"
            };
            j.guard(
                &format!("{case}, {when}: every server stays, and a damaged file is copied beside it"),
                still_shown && kept && copied && said && warned,
                json!({ "stillShown": still_shown, "hosts": p.listed(), "copied": copied, "said": said, "warned": warned }),
            );
        }
    }
    page.quit();
}

fn edits_that_outlive_other_saves(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("an unsaved edit in the dialog outlives removing and reordering other servers");
    let four = [
        ("e2e-one", "One"),
        ("e2e-two", "Two"),
        ("e2e-three", "Three"),
        ("e2e-four", "Four"),
    ];
    let p = Profile::seed(io, sandbox, "k", &four, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    edit_in_dialog(&mut dialog, "e2e-two");
    retype(&mut dialog, "Typed");
    let kept = p.block();
    dialog.key("enter");
    let (failed, _) = dialog.wait(SETTLE, |d| row_error(d).is_string());
    p.unblock(&kept);
    dialog.click("host-more:e2e-three");
    dialog.click("host-menu-remove");
    let (removed, _) = dialog.wait(SETTLE, |_| {
        p.listed() == ["e2e-one=One", "e2e-two=Two", "e2e-four=Four"]
    });
    let after_remove = painted(&dialog.dump(), "host-done:e2e-two");
    let center = |s: &mut Shell, id: &str| s.bounds_of(id).map(|b| b.center());
    if let (Some(from), Some(to)) = (
        center(&mut dialog, "host-select:e2e-four"),
        center(&mut dialog, "host-select:e2e-one"),
    ) {
        dialog.drag(from, to);
    }
    let (reordered, _) = dialog.wait(SETTLE, |_| {
        p.listed() == ["e2e-four=Four", "e2e-one=One", "e2e-two=Two"]
    });
    let after_reorder = painted(&dialog.dump(), "host-done:e2e-two");
    dialog.click("host-done:e2e-two");
    let (landed, _) = dialog.wait(SETTLE, |_| {
        p.listed() == ["e2e-four=Four", "e2e-one=One", "e2e-two=Typed"]
    });
    j.guard(
        "after a failed save, Remove and a drag leave the editor open, and Done then saves it",
        failed && removed && after_remove && reordered && after_reorder && landed,
        json!({
            "failed": failed,
            "removed": removed,
            "openAfterRemove": after_remove,
            "reordered": reordered,
            "openAfterReorder": after_reorder,
            "hosts": p.listed(),
        }),
    );
    dialog.quit();

    let p = Profile::seed(io, sandbox, "i", &four, Some("e2e-four"));
    let mut dialog = p.open_dialog();
    edit_in_dialog(&mut dialog, "e2e-two");
    retype(&mut dialog, "Two typed");
    let lock = p.hold_lock();
    dialog.key("enter");
    dialog.click("host-more:e2e-one");
    dialog.click("host-menu-remove");
    edit_in_dialog(&mut dialog, "e2e-three");
    retype(&mut dialog, "Three typed");
    drop(lock);
    dialog.wait(SETTLE, |_| {
        p.listed() == ["e2e-two=Two typed", "e2e-three=Three", "e2e-four=Four"]
    });
    dialog.wait(GRACE, |_| false);
    dialog.key("enter");
    let (landed, _) = dialog.wait(SETTLE, |_| {
        p.listed()
            == [
                "e2e-two=Two typed",
                "e2e-three=Three typed",
                "e2e-four=Four",
            ]
    });
    j.guard(
        "a save that settles after a row above it is removed marks its own row, not the next one",
        landed,
        json!({ "hosts": p.listed() }),
    );
    dialog.quit();

    j.step("a failed Add keeps its form, and Cancel undoes what leaving a field saved");
    let two = [("e2e-one", "One"), ("e2e-two", "Two")];
    let p = Profile::seed(io, sandbox, "f", &two, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    let lock = p.hold_lock();
    let kept = p.block();
    dialog.click("hosts-add");
    dialog.fill("hosts-add-label", "First");
    dialog.fill("hosts-add-destination", "e2e-first");
    dialog.key("enter");
    dialog.click("hosts-add");
    drop(lock);
    let (failed, _) = dialog.wait(SETTLE, |d| painted(d, "hosts-add-error"));
    p.unblock(&kept);
    dialog.click("hosts-add-confirm");
    let (landed, _) = dialog.wait(SETTLE, |_| {
        p.listed() == ["e2e-one=One", "e2e-two=Two", "e2e-first=First"]
    });
    j.guard(
        "pressing + while an Add is being saved does not lose it when it fails",
        failed && landed,
        json!({ "failed": failed, "hosts": p.listed() }),
    );

    edit_in_dialog(&mut dialog, "e2e-one");
    dialog.key("tab");
    retype(&mut dialog, "e2e-typo");
    dialog.key("tab");
    let (left, _) = dialog.wait(SETTLE, |_| p.listed()[0] == "e2e-typo=One");
    dialog.click("host-cancel:e2e-typo");
    let (put_back, _) = dialog.wait(SETTLE, |_| {
        p.listed()[0] == "e2e-one=One" && saved(&p.dir).active.as_deref() == Some("e2e-one")
    });
    j.guard(
        "Cancel puts back the address and the default server",
        left && put_back,
        json!({ "left": left, "hosts": p.listed(), "active": saved(&p.dir).active }),
    );

    edit_in_dialog(&mut dialog, "e2e-two");
    retype(&mut dialog, "Typed");
    let lock = p.hold_lock();
    let kept = p.block();
    dialog.key("tab");
    dialog.click("host-cancel:e2e-two");
    drop(lock);
    let (failed, _) = dialog.wait(SETTLE, |d| painted(d, "toast:card"));
    dialog.wait(GRACE, |_| false);
    let d = dialog.dump();
    p.unblock(&kept);
    let write_error = toast(&d).starts_with("could not write hosts.json");
    let closed = painted(&d, "host-more:e2e-two");
    j.guard(
        "Cancel during a save that fails closes the editor and reports the failed write",
        failed && write_error && closed && p.listed()[1] == "e2e-two=Two",
        json!({ "failed": failed, "writeError": write_error, "closed": closed, "hosts": p.listed() }),
    );
    dialog.quit();
}

fn typing_while_a_save_is_under_way(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("what is typed while a save is under way is kept");
    let two = [("e2e-one", "One"), ("e2e-two", "Two")];
    let p = Profile::seed(io, sandbox, "t", &two, None);
    let mut page = p.open_page();
    let lock = p.hold_lock();
    page.fill("servers-add-destination", "e2e-first");
    page.click("servers-add");
    page.fill("servers-add-destination", "e2e-second");
    drop(lock);
    let (first, _) = page.wait(SETTLE, |d| {
        row(d, "e2e-first").is_some_and(|r| r["state"] == json!("unreachable"))
    });
    page.click("servers-add");
    let (second, _) = page.wait(SETTLE, |_| {
        p.listed()
            == [
                "e2e-one=One",
                "e2e-two=Two",
                "e2e-first=e2e-first",
                "e2e-second=e2e-second",
            ]
    });
    j.guard(
        "a second server typed while the first is being added is still there to add",
        first && second,
        json!({ "first": first, "hosts": p.listed() }),
    );

    page.click("server-edit:e2e-two");
    page.fill("server-edit-label", "Sent");
    let lock = p.hold_lock();
    page.click("server-save");
    page.fill("server-edit-label", "Typed after");
    drop(lock);
    let (sent, _) = page.wait(SETTLE, |_| p.listed()[1] == "e2e-two=Sent");
    page.wait(GRACE, |_| false);
    page.click("server-save");
    let (after, d) = page.wait(SETTLE, |d| {
        p.listed()[1] == "e2e-two=Typed after" && !painted(d, "server-edit-label")
    });
    j.guard(
        "an edit typed on after Save keeps its editor, and Save then takes the rest",
        sent && after,
        json!({ "sent": sent, "host": p.listed()[1], "editorOpen": painted(&d, "server-edit-label") }),
    );
    page.quit();
}

fn a_switch_from_the_status_bar(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("a switch from the status bar that fails says so where the user is");
    let two = [("e2e-one", "One"), ("e2e-two", "Two")];
    let p = Profile::seed(io, sandbox, "m", &two, None);
    let mut shell = p.open();
    let ask = |shell: &mut Shell, row: &str| {
        shell.click("status");
        shell.wait(SETTLE, |d| painted(d, row));
        shell.click(row);
        shell.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    };
    ask(&mut shell, "server-menu:e2e-two");
    p.peer(|hosts| hosts.retain(|h| h.destination != "e2e-two"));
    shell.click("hosts-switch");
    let (gone, d) = shell.wait(SETTLE, |d| {
        painted(d, "toast:card") && toast(d) == "Two is no longer in the server list."
    });
    let stayed = hosts_model(&d)["relaunched"] == json!(false) && page(&d) == "home";
    shell.click("toast:dismiss");
    shell.wait(SETTLE, |d| !painted(d, "toast:card"));
    ask(&mut shell, "server-menu:e2e-one");
    let kept = p.block();
    shell.click("hosts-switch");
    let (unwritten, d) = shell.wait(SETTLE, |d| {
        painted(d, "toast:card") && toast(d).starts_with("could not write hosts.json")
    });
    p.unblock(&kept);
    j.guard(
        "a removed server and a failed write each raise a toast, and the window stays",
        gone && stayed && unwritten && hosts_model(&d)["relaunched"] == json!(false),
        json!({ "gone": gone, "stayed": stayed, "unwritten": unwritten, "relaunched": hosts_model(&d)["relaunched"] }),
    );
    shell.quit();
}

fn a_launch_while_the_lock_is_held(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("a launch reads the list while another window holds the lock");
    let two = [("e2e-one", "One"), ("e2e-two", "Two")];
    let p = Profile::seed(io, sandbox, "l", &two, Some("e2e-one"));
    let lock = p.hold_lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = p.dir.clone();
    std::thread::spawn(move || tx.send(hosts::target(&dir).profile_id()));
    let target = rx.recv_timeout(SETTLE).ok();
    let mut page = p.open_page();
    let shown = row(&page.dump(), "e2e-two").is_some();
    drop(lock);
    j.guard(
        "the launch target and the Servers page do not wait for it",
        target.as_deref() == Some("e2e-one") && shown,
        json!({ "target": target, "shown": shown }),
    );
    page.quit();
}

fn open_lost_dialog(shell: &mut Shell) {
    shell.click("status");
    shell.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
    shell.set_active(true);
}

fn close_dialog(shell: &mut Shell) {
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "hosts-dialog"));
}

fn retype_address(shell: &mut Shell, text: &str) {
    shell.key("tab");
    retype(shell, text);
}

fn list(d: &Value) -> &Value {
    &d["hosts"]["layer"]["list"]
}

fn told(d: &Value) -> Value {
    json!({
        "toast": painted(d, "toast:card").then(|| toast(d)),
        "body": d["shell"]["toast"]["body"],
        "action": d["shell"]["toast"]["action"],
    })
}

fn relaunched(d: &Value) -> bool {
    hosts_model(d)["relaunched"] == json!(true)
}

fn edits_when_the_dialog_closes(j: &mut Journey, io: &Io) {
    j.step("closing the dialog ends its editors and says what was not saved");
    let three = [
        ("e2e-one", "One"),
        ("e2e-two", "Two"),
        ("e2e-three", "Three"),
    ];
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let p = Profile::seed(io, &sandbox, "a", &three, None);
    let away = Profile::seed(io, &sandbox, "b", &three, None);
    let mut servers = p.open_page();
    let mut home = away.open();
    io.handle().block_on(server.kill());
    for shell in [&mut servers, &mut home] {
        shell.wait(SETTLE, |d| d["connection"]["state"] == json!("lost"));
    }

    open_lost_dialog(&mut servers);
    edit_in_dialog(&mut servers, "e2e-two");
    retype(&mut servers, "First try");
    close_dialog(&mut servers);
    let (first, _) = servers.wait(SETTLE, |_| p.listed()[1] == "e2e-two=First try");
    servers.click("server-edit:e2e-two");
    servers.fill("server-edit-label", "Final");
    servers.click("server-save");
    servers.wait(SETTLE, |_| p.listed()[1] == "e2e-two=Final");
    open_lost_dialog(&mut servers);
    let d = servers.dump();
    let (open, shown) = (list(&d)["editing"].clone(), list(&d)["draft"][1].clone());
    j.guard(
        "Escape saves an edit and ends its editor, so the dialog reopens on what the Servers page saved since",
        first
            && open == json!([])
            && shown == json!({ "label": "Final", "destination": "e2e-two" }),
        json!({ "savedOnEscape": first, "editing": open, "row": shown }),
    );
    if painted(&d, "host-more:e2e-two") {
        edit_in_dialog(&mut servers, "e2e-two");
        retype_address(&mut servers, "e2e-moved");
        servers.key("enter");
        servers.wait(SETTLE, |_| p.listed()[1].starts_with("e2e-moved="));
    }
    let hosts = p.listed();
    j.guard(
        "changing only the address after that keeps the newer name",
        hosts == ["e2e-one=One", "e2e-moved=Final", "e2e-three=Three"],
        json!({ "hosts": hosts }),
    );
    servers.quit();

    open_lost_dialog(&mut home);
    edit_in_dialog(&mut home, "e2e-two");
    retype(&mut home, "Two typed");
    away.peer(|hosts| hosts.retain(|h| h.destination != "e2e-two"));
    close_dialog(&mut home);
    let (said, d) = home.wait(SETTLE, |d| painted(d, "toast:card"));
    let clear = home
        .bounds_of("toast:card")
        .zip(home.bounds_of("recovery"))
        .is_some_and(|(toast, lost)| toast.bottom() <= lost.top());
    j.guard(
        "an edit refused after Escape is told in a toast with the text, clear of the lost-connection card",
        said && clear
            && page(&d) == "home"
            && toast(&d) == "Two is no longer in the server list."
            && d["shell"]["toast"]["body"] == json!("Not saved: Two typed (e2e-two)."),
        json!({ "page": page(&d), "clear": clear, "told": told(&d) }),
    );
    home.click("toast:dismiss");

    open_lost_dialog(&mut home);
    edit_in_dialog(&mut home, "e2e-one");
    retype_address(&mut home, "bad name");
    edit_in_dialog(&mut home, "e2e-three");
    retype(&mut home, "Three typed");
    away.peer(|hosts| hosts.retain(|h| h.destination != "e2e-three"));
    close_dialog(&mut home);
    home.wait(SETTLE, |d| toast(d).contains("Three is no longer"));
    let d = home.dump();
    let body = d["shell"]["toast"]["body"].as_str().unwrap_or_default();
    j.guard(
        "text that breaks a rule and a refused edit, both open on Escape, share one toast",
        body.contains("One (bad name)")
            && body.contains("Three typed (e2e-three)")
            && away.listed() == ["e2e-one=One"],
        json!({ "told": told(&d), "hosts": away.listed() }),
    );
    home.click("toast:dismiss");

    open_lost_dialog(&mut home);
    home.click("hosts-add");
    home.fill("hosts-add-label", "New");
    home.fill("hosts-add-destination", "e2e-new");
    let lock = away.hold_lock();
    let kept = away.block();
    home.key("enter");
    close_dialog(&mut home);
    drop(lock);
    let (said, d) = home.wait(SETTLE, |d| painted(d, "toast:card"));
    away.unblock(&kept);
    let body = d["shell"]["toast"]["body"].clone();
    open_lost_dialog(&mut home);
    home.click("hosts-add-confirm");
    let (landed, _) = home.wait(SETTLE, |_| away.listed() == ["e2e-one=One", "e2e-new=New"]);
    j.guard(
        "an Add that fails after Escape is told too, and its form is still there to retry",
        said && toast(&d).starts_with("could not write hosts.json")
            && body == json!("Not saved: New (e2e-new).")
            && landed,
        json!({ "said": said, "body": body, "hosts": away.listed() }),
    );
    home.quit();
}

fn edits_when_the_server_changes(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    j.step("a switch with something left to say waits for Relaunch");
    let three = [
        ("e2e-one", "One"),
        ("e2e-two", "Two"),
        ("e2e-three", "Three"),
    ];
    let p = Profile::seed(io, sandbox, "g", &three, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    edit_in_dialog(&mut dialog, "e2e-two");
    retype_address(&mut dialog, "bad name");
    dialog.click("host-select:e2e-three");
    dialog.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    dialog.click("hosts-switch");
    dialog.wait(SETTLE, |d| painted(d, "toast:card") || relaunched(d));
    let d = dialog.dump();
    let waited = !relaunched(&d);
    let switched = saved(&p.dir).active;
    dialog.click("toast:action");
    let (went, _) = dialog.wait(GRACE, relaunched);
    j.guard(
        "text that breaks a rule is told before the window goes",
        waited
            && went
            && switched.as_deref() == Some("e2e-three")
            && d["shell"]["toast"]["body"] == json!("Not saved: Two (bad name)."),
        json!({ "waited": waited, "active": switched, "told": told(&d), "relaunchedOnAction": went }),
    );
    dialog.quit();

    let p = Profile::seed(io, sandbox, "h", &three, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    dialog.click("host-select:e2e-three");
    dialog.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    std::fs::write(p.file(), "{").expect("damage hosts.json");
    dialog.click("hosts-switch");
    dialog.wait(SETTLE, |d| painted(d, "toast:card") || relaunched(d));
    let d = dialog.dump();
    let waited = !relaunched(&d);
    dialog.click("toast:action");
    let (went, _) = dialog.wait(GRACE, relaunched);
    j.guard(
        "so is a damaged file the switch had to rebuild",
        waited
            && went
            && toast(&d) == "hosts.json was damaged."
            && saved(&p.dir).active.as_deref() == Some("e2e-three")
            && p.listed().len() == 3,
        json!({ "waited": waited, "toast": toast(&d), "hosts": p.listed(), "relaunchedOnAction": went }),
    );
    dialog.quit();

    j.step("each failure says what failed, and stays while its editor does");
    let p = Profile::seed(io, sandbox, "e", &three, Some("e2e-one"));
    let mut dialog = p.open_dialog();
    edit_in_dialog(&mut dialog, "e2e-two");
    retype(&mut dialog, "Two typed");
    p.peer(|hosts| hosts.retain(|h| h.destination != "e2e-two"));
    dialog.key("enter");
    dialog.wait(SETTLE, |d| painted(d, "toast:card"));
    dialog.click("host-more:e2e-three");
    dialog.click("host-menu-remove");
    dialog.wait(SETTLE, |_| p.listed() == ["e2e-one=One"]);
    dialog.wait(GRACE, |_| false);
    let errors = list(&dialog.dump())["rowErrors"].clone();
    j.guard(
        "a refusal stays on its row after another save lands",
        errors == json!([{ "row": 1, "error": "Two is no longer in the server list." }]),
        json!({ "rowErrors": errors }),
    );
    dialog.click("host-cancel:e2e-two");

    edit_in_dialog(&mut dialog, "e2e-one");
    retype_address(&mut dialog, "e2e-typo");
    dialog.key("tab");
    dialog.wait(SETTLE, |_| p.listed() == ["e2e-typo=One"]);
    dialog.wait(GRACE, |_| false);
    let kept = p.block();
    dialog.click("host-cancel:e2e-typo");
    dialog.wait(SETTLE, |d| toast(d).starts_with("could not write"));
    dialog.wait(GRACE, |_| false);
    let d = dialog.dump();
    p.unblock(&kept);
    j.guard(
        "a Cancel that cannot be written says so, not that the server is gone",
        toast(&d).starts_with("could not write hosts.json")
            && !toast(&d).contains("no longer in the server list")
            && d["shell"]["toast"]["body"] == json!("Not saved: One (e2e-one)."),
        json!({ "body": d["shell"]["toast"]["body"] }),
    );
    dialog.quit();
}
