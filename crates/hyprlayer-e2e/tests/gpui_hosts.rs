//! The hosts surfaces on every platform, with an ssh that reaches nothing: the Servers page adds,
//! validates, tests, edits and removes hosts in `hosts.json`; the status-bar menu switches behind
//! a confirm; a failed write keeps the draft; and a launch that never connects blocks behind the
//! server dialog. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_client::hosts::{self, Host, HostsFile, Target};
use hyprlayer_client::ssh::Ssh;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, unreachable_ssh, Shell};
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

fn servers(d: &Value) -> &Value {
    &d["shell"]["servers"]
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
    let mut j = Journey::new("gpui_hosts", &sandbox);
    j.alias(
        format!("v{}", hyprlayer_server::VERSION),
        "v$SERVER_VERSION",
    );
    let _server = io.handle().block_on(Server::start(&sandbox));
    let config_dir = sandbox.root.join("desktop").join("config");
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", |config| {
        config.ssh = Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh")));
    });

    j.step("open the Servers page");
    let (up, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let (_, handled) = shell.chord("nav.settings");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "servers-page"));
    j.guard(
        "nav.settings opens the page with this machine as the connected default",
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
    let mut refused = Vec::new();
    for bad in ["-oProxyCommand=sh", "local", "https://devbox", "two words"] {
        shell.fill("servers-add-destination", bad);
        let d = shell.dump();
        shell.click("servers-add");
        refused.push(json!({ "typed": bad, "error": servers(&d)["addError"] }));
    }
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
    let d = shell.dump();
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
    let mut file = saved(&config_dir);
    file.hosts.push(Host {
        destination: "e2e-later".into(),
        label: "Later".into(),
    });
    hosts::save(&config_dir, &file).expect("write hosts.json");
    shell.click("status");
    let d = shell.dump();
    let menu = painted(&d, "server-menu")
        && painted(&d, "server-menu:e2e-later")
        && painted(&d, "server-menu-manage");
    shell.click("server-menu:e2e-later");
    let d = shell.dump();
    let confirm = painted(&d, "hosts-switch-title")
        && !painted(&d, "server-menu")
        && hosts_model(&d)["relaunched"] == json!(false);
    shell.click("hosts-switch");
    let d = shell.dump();
    let switched = saved(&config_dir);
    j.guard(
        "the menu lists the new host; confirming writes it active and relaunches",
        menu && confirm
            && switched.active.as_deref() == Some("e2e-later")
            && hosts_model(&d)["relaunched"] == json!(true),
        json!({ "active": switched.active, "relaunched": hosts_model(&d)["relaunched"] }),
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
    let mut blocked = Shell::open_as(&io, &sandbox, "unreachable", |config| {
        config.ssh = Ssh::new(unreachable_ssh(&sandbox, env!("CARGO_BIN_EXE_fake-ssh")));
        config.target = Target::Remote(Host {
            destination: "e2e-gone".into(),
            label: "Gone".into(),
        });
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
    blocked.click("status");
    let d = blocked.dump();
    j.guard(
        "the shell behind it takes no clicks",
        !painted(&d, "status-popover") && painted(&d, "hosts-dialog"),
        json!({}),
    );
    blocked.click("hosts-relaunch");
    let d = blocked.dump();
    j.guard(
        "Relaunch restarts the client",
        hosts_model(&d)["relaunched"] == json!(true),
        json!({ "relaunched": hosts_model(&d)["relaunched"] }),
    );
    blocked.quit();
    j.finish();
}
