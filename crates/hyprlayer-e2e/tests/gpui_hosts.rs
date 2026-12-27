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
    j.finish();
}
