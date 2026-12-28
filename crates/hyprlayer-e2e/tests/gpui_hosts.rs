//! The hosts surfaces on every platform, with an ssh that reaches nothing: the Servers page adds,
//! validates, tests, edits and removes hosts in `hosts.json`; the status-bar menu switches behind
//! a confirm; a failed write keeps the draft; and a launch that never connects blocks behind the
//! server dialog. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_client::hosts::{self, Host, HostsFile};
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

fn toast(d: &Value) -> &str {
    d["shell"]["toast"]["message"].as_str().unwrap_or_default()
}

fn listed(config: &Path) -> Vec<String> {
    saved(config)
        .hosts
        .iter()
        .map(|h| format!("{}={}", h.destination, h.label))
        .collect()
}

fn host(destination: &str, label: &str) -> Host {
    Host {
        destination: destination.into(),
        label: label.into(),
    }
}

fn peer_write(config: &Path, edit: impl FnOnce(&mut HostsFile)) {
    let mut file = hosts::load(config);
    edit(&mut file);
    hosts::save(config, &file).expect("peer writes hosts.json");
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
    let (saved_gone, _) = shell.wait(SETTLE, |_| {
        destinations(&saved(&config_dir)) == ["e2e-down"]
    });
    j.guard(
        "Remove asks first, then forgets it",
        asked && gone && saved_gone,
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

    merge_and_refusals(&mut j, &io, &sandbox);

    j.finish();
}

fn merge_and_refusals(j: &mut Journey, io: &Io, sandbox: &Sandbox) {
    let open_servers = |name: &str, seed: HostsFile| {
        let dir = sandbox.root.join(name).join("config");
        std::fs::create_dir_all(&dir).expect("create profile config");
        hosts::save(&dir, &seed).expect("seed hosts.json");
        let mut shell = Shell::open_as(io, sandbox, name, |config| Config {
            ssh: Ssh::new(unreachable_ssh(sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
            ..config
        });
        shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
        shell.chord("nav.settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
        shell.click("quick-settings:link:servers");
        let first = seed.hosts[0].destination.clone();
        shell.wait(SETTLE, |d| {
            painted(d, "servers-page") && row(d, &first).is_some()
        });
        (dir, shell)
    };

    j.step("saving merges with another client's add, edit and remove and updates the window");
    let (merge_dir, mut page) = open_servers(
        "merge",
        HostsFile {
            hosts: vec![
                host("e2e-one", "One"),
                host("e2e-two", "Two"),
                host("e2e-three", "Three"),
            ],
            active: None,
            local_profile: None,
        },
    );
    page.click("server-edit:e2e-one");
    page.fill("server-edit-label", "One local");
    peer_write(&merge_dir, |f| {
        f.hosts[1].label = "Two by peer".into();
        f.hosts.retain(|h| h.destination != "e2e-three");
        f.hosts.push(host("e2e-peer", "Peer"));
    });
    page.click("server-save");
    let (saved_ok, d) = page.wait(SETTLE, |d| servers(d)["editing"].is_null());
    let merged = listed(&merge_dir);
    let shown_merged = row(&d, "e2e-one").is_some_and(|r| r["name"] == json!("One local"))
        && row(&d, "e2e-two").is_some_and(|r| r["name"] == json!("Two by peer"))
        && row(&d, "e2e-peer").is_some_and(|r| r["name"] == json!("Peer"))
        && row(&d, "e2e-three").is_none();
    j.guard(
        "disk keeps peer add, edit and remove alongside this edit, and the window shows the merged list",
        saved_ok
            && merged == ["e2e-one=One local", "e2e-two=Two by peer", "e2e-peer=Peer"]
            && shown_merged,
        json!({ "hosts": merged, "shownMerged": shown_merged }),
    );

    j.step("a refused save keeps the file and shows a toast with the reason and unsaved text");
    page.click("server-edit:e2e-two");
    page.fill("server-edit-label", "Two unsaved");
    peer_write(&merge_dir, |f| {
        f.hosts.retain(|h| h.destination != "e2e-two");
    });
    page.click("server-save");
    let (gone_told, d_gone) = page.wait(SETTLE, |d| {
        painted(d, "toast:card") && row(d, "e2e-two").is_none()
    });
    let gone_hosts = listed(&merge_dir);
    let gone_msg = toast(&d_gone).to_string();
    j.guard(
        "editing a removed server refuses without overwriting and toasts reason and unsaved text",
        gone_told
            && gone_hosts == ["e2e-one=One local", "e2e-peer=Peer"]
            && gone_msg
                == "Two by peer is no longer in the server list. Not saved: Two unsaved (e2e-two).",
        json!({ "hosts": gone_hosts, "toast": gone_msg }),
    );
    page.click("server-cancel");
    page.click("toast:dismiss");
    page.wait(SETTLE, |d| !painted(d, "toast:card"));

    peer_write(&merge_dir, |f| f.hosts.push(host("e2e-taken", "Peer box")));
    page.fill("servers-add-destination", "e2e-taken");
    page.fill("servers-add-label", "My box");
    page.click("servers-add");
    let (taken_told, d_taken) = page.wait(SETTLE, |d| painted(d, "toast:card"));
    let taken_hosts = listed(&merge_dir);
    let taken_msg = toast(&d_taken).to_string();
    j.guard(
        "adding a taken address refuses without overwriting and toasts reason and unsaved text",
        taken_told
            && taken_hosts == ["e2e-one=One local", "e2e-peer=Peer", "e2e-taken=Peer box"]
            && taken_msg
                == "e2e-taken is already in the server list. Not saved: My box (e2e-taken).",
        json!({ "hosts": taken_hosts, "toast": taken_msg }),
    );
    page.click("toast:dismiss");
    page.wait(SETTLE, |d| !painted(d, "toast:card"));

    let damaged = "{not valid json";
    std::fs::write(merge_dir.join("hosts.json"), damaged).expect("damage hosts.json");
    page.fill("servers-add-destination", "e2e-after-damage");
    page.fill("servers-add-label", "After");
    page.click("servers-add");
    let (damage_told, d_damage) = page.wait(SETTLE, |d| painted(d, "toast:card"));
    let still_damaged =
        std::fs::read_to_string(merge_dir.join("hosts.json")).unwrap_or_default() == damaged;
    let damage_msg = toast(&d_damage).to_string();
    j.guard(
        "a damaged hosts.json is never overwritten and shows a toast with the unsaved text",
        damage_told
            && still_damaged
            && damage_msg
                == "hosts.json is damaged and was not overwritten. Not saved: After (e2e-after-damage).",
        json!({ "stillDamaged": still_damaged, "toast": damage_msg }),
    );
    page.quit();

    j.step("a switch to a server another client removed does not relaunch and shows a toast");
    let (sw_dir, mut sw) = open_servers(
        "switch-gone",
        HostsFile {
            hosts: vec![host("e2e-stay", "Stay"), host("e2e-vanish", "Vanish")],
            active: None,
            local_profile: None,
        },
    );
    sw.click("server-default:e2e-vanish");
    sw.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    peer_write(&sw_dir, |f| {
        f.hosts.retain(|h| h.destination != "e2e-vanish");
    });
    sw.click("hosts-switch");
    let (sw_told, d_sw) = sw.wait(SETTLE, |d| {
        painted(d, "toast:card") || hosts_model(d)["relaunched"] == json!(true)
    });
    let after_sw = saved(&sw_dir);
    let sw_msg = toast(&d_sw).to_string();
    j.guard(
        "refused switch keeps the window, leaves active unchanged, and toasts why",
        sw_told
            && hosts_model(&d_sw)["relaunched"] == json!(false)
            && after_sw.active.is_none()
            && destinations(&after_sw) == ["e2e-stay"]
            && sw_msg == "Vanish is no longer in the server list.",
        json!({
            "relaunched": hosts_model(&d_sw)["relaunched"],
            "active": after_sw.active,
            "hosts": destinations(&after_sw),
            "toast": sw_msg,
        }),
    );
    sw.quit();

    j.step("switching from the dialog writes its edit and new active server while keeping peer servers");
    let dlg_dir = sandbox.root.join("ds").join("config");
    std::fs::create_dir_all(&dlg_dir).expect("create dialog-switch config");
    hosts::save(
        &dlg_dir,
        &HostsFile {
            hosts: vec![host("e2e-one", "One"), host("e2e-two", "Two")],
            active: Some("e2e-one".into()),
            local_profile: None,
        },
    )
    .expect("seed dialog-switch hosts.json");
    let mut dlg = Shell::open_as(io, sandbox, "ds", |config| Config {
        ssh: Ssh::new(unreachable_ssh(sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        target: hosts::target(&config.paths.config),
        ..config
    });
    dlg.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
    dlg.set_active(true);
    dlg.click("host-more:e2e-one");
    dlg.click("host-menu-edit");
    dlg.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([0])
    });
    dlg.key("tab");
    dlg.clear_field();
    dlg.type_text("e2e-new");
    peer_write(&dlg_dir, |f| f.hosts.push(host("e2e-peer", "Peer")));
    dlg.click("host-select:e2e-two");
    dlg.wait(SETTLE, |d| painted(d, "hosts-switch-title"));
    dlg.click("hosts-switch");
    let (_, d_dlg) = dlg.wait(SETTLE, |d| {
        hosts_model(d)["relaunched"] == json!(true) || painted(d, "toast:card")
    });
    let relaunched = hosts_model(&d_dlg)["relaunched"] == json!(true);
    let dlg_file = saved(&dlg_dir);
    let dlg_hosts = listed(&dlg_dir);
    j.guard(
        "dialog switch saves the renamed destination, switches active, and keeps the peer server",
        relaunched
            && dlg_file.active.as_deref() == Some("e2e-two")
            && dlg_hosts == ["e2e-new=One", "e2e-two=Two", "e2e-peer=Peer"],
        json!({ "active": dlg_file.active, "hosts": dlg_hosts, "relaunched": relaunched }),
    );
    dlg.quit();

    j.step("merging a peer server keeps an open row editor alive for further typing");
    let keep_dir = sandbox.root.join("ke").join("config");
    std::fs::create_dir_all(&keep_dir).expect("create dialog-keep-edit config");
    hosts::save(
        &keep_dir,
        &HostsFile {
            hosts: vec![host("e2e-one", "One"), host("e2e-two", "Two")],
            active: Some("e2e-one".into()),
            local_profile: None,
        },
    )
    .expect("seed dialog-keep-edit hosts.json");
    let mut keep = Shell::open_as(io, sandbox, "ke", |config| Config {
        ssh: Ssh::new(unreachable_ssh(sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        target: hosts::target(&config.paths.config),
        ..config
    });
    keep.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
    keep.set_active(true);
    peer_write(&keep_dir, |f| f.hosts.push(host("e2e-peer", "Peer")));
    keep.click("host-more:e2e-one");
    keep.click("host-menu-edit");
    keep.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([0])
    });
    keep.clear_field();
    keep.type_text("One edited");
    keep.key("tab");
    let (merged_in, d_merged) = keep.wait(SETTLE, |d| {
        listed(&keep_dir) == ["e2e-one=One edited", "e2e-two=Two", "e2e-peer=Peer"]
            && d["hosts"]["layer"]["list"]["draft"]
                .as_array()
                .is_some_and(|rows| rows.len() == 3)
    });
    let stayed_open = d_merged["hosts"]["layer"]["list"]["editing"] == json!([0]);
    if stayed_open {
        keep.clear_field();
        keep.type_text("e2e-renamed");
        keep.key("enter");
        keep.wait(SETTLE, |d| {
            d["hosts"]["layer"]["list"]["editing"] == json!([])
                && listed(&keep_dir) == ["e2e-renamed=One edited", "e2e-two=Two", "e2e-peer=Peer"]
        });
    }
    let keep_hosts = listed(&keep_dir);
    j.guard(
        "after a merged save lands, typing in the destination still saves and keeps the peer server",
        merged_in
            && stayed_open
            && keep_hosts == ["e2e-renamed=One edited", "e2e-two=Two", "e2e-peer=Peer"],
        json!({ "stayedOpen": stayed_open, "hosts": keep_hosts }),
    );

    j.step("Cancel after a peer server merges in puts the edited row back and keeps the peer");
    peer_write(&keep_dir, |f| f.hosts.push(host("e2e-peer-2", "Peer 2")));
    keep.click("host-more:e2e-two");
    keep.click("host-menu-edit");
    keep.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([1])
    });
    keep.clear_field();
    keep.type_text("Two temp");
    keep.key("tab");
    let (merged_cancel, d_mc) = keep.wait(SETTLE, |d| {
        listed(&keep_dir)
            == [
                "e2e-renamed=One edited",
                "e2e-two=Two temp",
                "e2e-peer=Peer",
                "e2e-peer-2=Peer 2",
            ]
            && d["hosts"]["layer"]["list"]["draft"]
                .as_array()
                .is_some_and(|rows| rows.len() == 4)
    });
    let open_for_cancel = d_mc["hosts"]["layer"]["list"]["editing"] == json!([1]);
    if open_for_cancel {
        keep.click("host-cancel:e2e-two");
        keep.wait(SETTLE, |d| {
            d["hosts"]["layer"]["list"]["editing"] == json!([])
                && listed(&keep_dir)
                    == [
                        "e2e-renamed=One edited",
                        "e2e-two=Two",
                        "e2e-peer=Peer",
                        "e2e-peer-2=Peer 2",
                    ]
        });
    }
    let cancel_hosts = listed(&keep_dir);
    j.guard(
        "Cancel restores the original label and keeps the merged peer server",
        merged_cancel
            && open_for_cancel
            && cancel_hosts
                == [
                    "e2e-renamed=One edited",
                    "e2e-two=Two",
                    "e2e-peer=Peer",
                    "e2e-peer-2=Peer 2",
                ],
        json!({ "stayedOpen": open_for_cancel, "hosts": cancel_hosts }),
    );
    keep.quit();

    j.step("an untouched open editor drops when Settings changes the server's label");
    let (stale_dir, mut stale) = open_servers(
        "st",
        HostsFile {
            hosts: vec![host("e2e-one", "One"), host("e2e-two", "Two")],
            active: None,
            local_profile: None,
        },
    );
    let open_dialog = |shell: &mut Shell| {
        shell.cx.update(|cx| {
            let hosts = shell.desktop.read(cx).navigation.read(cx).hosts.clone();
            hosts.update(cx, |h, cx| h.show_dialog(cx));
        });
    };
    let mut stale_checks = Vec::new();
    for (button, next_label) in [
        ("host-cancel:e2e-one", "New"),
        ("host-done:e2e-one", "Newer"),
    ] {
        open_dialog(&mut stale);
        stale.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
        stale.set_active(true);
        stale.click("host-more:e2e-one");
        stale.click("host-menu-edit");
        stale.wait(SETTLE, |d| {
            d["hosts"]["layer"]["list"]["editing"] == json!([0])
        });
        stale.key("escape");
        stale.wait(SETTLE, |d| !painted(d, "hosts-dialog"));
        stale.click("server-edit:e2e-one");
        stale.fill("server-edit-label", next_label);
        stale.click("server-save");
        stale.wait(SETTLE, |d| {
            servers(d)["editing"].is_null()
                && listed(&stale_dir) == [format!("e2e-one={next_label}"), "e2e-two=Two".into()]
        });
        open_dialog(&mut stale);
        let (_, d_reopen) = stale.wait(SETTLE, |d| painted(d, "hosts-dialog"));
        let closed_on_reopen = d_reopen["hosts"]["layer"]["list"]["editing"] == json!([]);
        let shown_label = d_reopen["hosts"]["layer"]["list"]["draft"][0]["label"].clone();
        if !closed_on_reopen && painted(&d_reopen, button) {
            stale.click(button);
            stale.wait(Duration::from_secs(2), |d| {
                d["hosts"]["layer"]["list"]["editing"] == json!([])
            });
        }
        stale.key("escape");
        stale.wait(SETTLE, |d| !painted(d, "hosts-dialog"));
        let after = listed(&stale_dir);
        stale_checks.push(json!({
            "action": button,
            "closed": closed_on_reopen,
            "shown": shown_label,
            "kept": after == [format!("e2e-one={next_label}"), "e2e-two=Two".into()],
        }));
    }
    let all_stale_ok = stale_checks
        .iter()
        .all(|c| c["closed"] == json!(true) && c["kept"] == json!(true));
    j.guard(
        "reopening after Settings renames the row closes the untouched editor and keeps the new label",
        all_stale_ok,
        json!({ "checks": stale_checks }),
    );
    stale.quit();

    j.step("after a refused duplicate address in the dialog, later edits and adds still save");
    let dup_dir = sandbox.root.join("du").join("config");
    std::fs::create_dir_all(&dup_dir).expect("create dialog-refused-dup config");
    hosts::save(
        &dup_dir,
        &HostsFile {
            hosts: vec![host("e2e-one", "One"), host("e2e-two", "Two")],
            active: Some("e2e-one".into()),
            local_profile: None,
        },
    )
    .expect("seed dialog-refused-dup hosts.json");
    let mut dup = Shell::open_as(io, sandbox, "du", |config| Config {
        ssh: Ssh::new(unreachable_ssh(sandbox, env!("CARGO_BIN_EXE_fake-ssh"))),
        target: hosts::target(&config.paths.config),
        ..config
    });
    dup.wait(SETTLE, |d| painted(d, "host-more:e2e-one"));
    dup.set_active(true);
    peer_write(&dup_dir, |f| f.hosts.push(host("e2e-x", "Peer X")));
    dup.click("host-more:e2e-one");
    dup.click("host-menu-edit");
    dup.wait(SETTLE, |d| {
        d["hosts"]["layer"]["list"]["editing"] == json!([0])
    });
    dup.key("tab");
    dup.clear_field();
    dup.type_text("e2e-x");
    dup.key("tab");
    let (refused, d_dup) = dup.wait(SETTLE, |d| {
        painted(d, "toast:card")
            && d["hosts"]["layer"]["list"]["draft"]
                .as_array()
                .is_some_and(|rows| rows.len() == 3)
    });
    let editor_closed = d_dup["hosts"]["layer"]["list"]["editing"] == json!([]);
    dup.click("toast:dismiss");
    dup.click("host-more:e2e-two");
    dup.click("host-menu-edit");
    let (edit_two_opened, _) = dup.wait(Duration::from_secs(3), |d| {
        d["hosts"]["layer"]["list"]["editing"]
            .as_array()
            .is_some_and(|e| e.contains(&json!(1)))
    });
    if edit_two_opened {
        dup.clear_field();
        dup.type_text("Two updated");
        dup.key("enter");
    }
    let (edit_saved, _) = dup.wait(Duration::from_secs(3), |_| {
        listed(&dup_dir) == ["e2e-one=One", "e2e-two=Two updated", "e2e-x=Peer X"]
    });
    dup.click("hosts-add");
    dup.fill("hosts-add-label", "Added");
    dup.fill("hosts-add-destination", "e2e-added");
    dup.key("enter");
    let (add_saved, _) = dup.wait(Duration::from_secs(3), |_| {
        listed(&dup_dir)
            == [
                "e2e-one=One",
                "e2e-two=Two updated",
                "e2e-x=Peer X",
                "e2e-added=Added",
            ]
    });
    let dup_hosts = listed(&dup_dir);
    j.guard(
        "refused duplicate address closes its editor so later edits and adds save cleanly",
        refused && editor_closed && edit_saved && add_saved,
        json!({
            "editorClosed": editor_closed,
            "editSaved": edit_saved,
            "addSaved": add_saved,
            "hosts": dup_hosts,
        }),
    );
    dup.quit();
}
