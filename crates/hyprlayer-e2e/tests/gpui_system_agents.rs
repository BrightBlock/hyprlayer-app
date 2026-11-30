//! A bundle-managed System agent in the Workshop: read-only in the editor and its menu, with
//! Duplicate as the way to an editable copy. Needs `--features gpui`.
#![cfg(unix)] // windows: the hyprlayer CLI links no agent bundle into the sandbox's home

use std::path::Path;
use std::time::Duration;

use gpui::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
use hyprlayer_core::agents::AgentFile;
use hyprlayer_desktop::features::workshop::Section;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

fn library(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["view"]
}

fn editor(dump: &Value) -> &Value {
    &library(dump)["editor"]
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["toast"]
}

/// A right click on a tracked element, as `drive::click` sends a left one.
fn right_click(shell: &mut Shell, id: &str) -> bool {
    shell.cx.run_until_parked();
    let Some(bounds) = shell.cx.read(|cx| Tracker::find(cx, id)) else {
        return false;
    };
    let position = bounds.center();
    let modifiers = Modifiers::default();
    let sent = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Right,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            );
        })
        .is_ok();
    shell.cx.run_until_parked();
    sent
}

fn list(io: &Io, j: &mut Journey, client: &RpcClient) -> Vec<AgentFile> {
    io.handle().block_on(async {
        let agents = j
            .call(client, Request::ListAgentFiles { project_path: None })
            .await
            .expect("list_agent_files");
        serde_json::from_value(agents).expect("decode the agent files")
    })
}

#[test]
fn gpui_system_agents() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_system_agents", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);
    let (connected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.nav(|n, _, cx| n.open_workshop(Section::System, None, cx));
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "agent-library:system"));

    j.step("a managed agent opens read-only: no Save or More, and typing changes nothing");
    let managed = list(&io, &mut j, &client).into_iter().find(|a| a.managed);
    let path = managed.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    // Bundle agent names change with the CLI's release, so only paths and flags are recorded.
    j.alias(&path, "$MANAGED");
    let row = format!("agent-row:{path}");
    let bytes = std::fs::read(&path).ok();
    shell.wait(SETTLE, |d| painted(d, "agent-search"));
    // The bundle lists many System agents; the filter brings this one above the fold.
    shell.click("agent-search");
    shell.type_text(managed.as_ref().map_or("", |a| a.name.as_str()));
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (selected, d) = shell.wait(SETTLE, |d| editor(d)["path"] == path.as_str());
    let name = editor(&d)["name"].clone();
    let chrome = json!({
        "readOnly": editor(&d)["readOnly"],
        "system": editor(&d)["system"],
        "save": painted(&d, "agent-save"),
        "more": painted(&d, "agent-more"),
        "cancel": painted(&d, "agent-cancel"),
    });
    shell.click("agent-field:name");
    shell.type_text("zzz");
    shell.click("agent-editor-tab:capabilities");
    shell.wait(SETTLE, |d| painted(d, "agent-tool:Read"));
    shell.click("agent-tool:Read");
    let d = shell.dump();
    j.guard(
        "the server lists a managed agent, and its row opens the editor",
        connected && opened && managed.is_some() && shown && selected,
        json!({ "managed": managed.as_ref().map(|a| a.managed) }),
    );
    j.guard(
        "the editor is read-only, with no Save, More actions or Cancel",
        chrome
            == json!({
                "readOnly": true,
                "system": true,
                "save": false,
                "more": false,
                "cancel": false,
            }),
        chrome,
    );
    j.guard(
        "typing into the name and flipping a tool leave the draft clean and the file's bytes alone",
        editor(&d)["name"] == name
            && editor(&d)["dirty"] == false
            && std::fs::read(&path).ok() == bytes
            && bytes.is_some(),
        json!({ "dirty": editor(&d)["dirty"], "sameName": editor(&d)["name"] == name }),
    );

    j.step("its menu has no Move or Delete, and Duplicate makes an editable copy of your own");
    let menu_opened = right_click(&mut shell, &row);
    let (menu, d) = shell.wait(SETTLE, |d| painted(d, "agent-menu:duplicate"));
    let items: Vec<&str> = ["open", "duplicate", "default", "move", "export", "delete"]
        .into_iter()
        .filter(|k| painted(&d, &format!("agent-menu:{k}")))
        .collect();
    j.guard(
        "the menu offers Open, Duplicate, Set as default and Export only",
        menu_opened && menu && items == ["open", "duplicate", "default", "export"],
        json!({ "items": items }),
    );
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| {
        library(d)["menu"].is_null() && !painted(d, "agent-menu:duplicate")
    });
    let reopened = right_click(&mut shell, &row);
    let (menu, d) = shell.wait(SETTLE, |d| painted(d, "agent-menu:duplicate"));
    j.guard(
        "Escape closes the menu, and a right click opens it again",
        closed && reopened && menu,
        json!({ "closed": closed, "reopened": menu }),
    );
    let after = toast(&d)["shown"].as_u64().unwrap_or_default();
    shell.click("agent-menu:duplicate");
    let (duplicated, d) = shell.wait(SETTLE, |d| {
        toast(d)["shown"].as_u64().unwrap_or_default() > after
            && toast(d)["message"] == "Duplicated 1 agent"
    });
    let copy_name = format!("{} copy", name.as_str().unwrap_or_default());
    let copy = list(&io, &mut j, &client)
        .into_iter()
        .find(|a| a.name == copy_name);
    let copy_path = copy.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    j.alias(&copy_path, "$COPY");
    let plain = std::fs::symlink_metadata(&copy_path).is_ok_and(|m| m.file_type().is_file());
    j.guard(
        "the copy is a plain file in ~/.claude/agents that lists as yours, and the original is untouched",
        duplicated
            && copy
                .as_ref()
                .is_some_and(|a| !a.managed && a.source == "user" && a.plugin.is_none())
            && plain
            && Path::new(&copy_path).starts_with(&sandbox.home)
            && std::fs::read(&path).ok() == bytes,
        json!({
            "toast": toast(&d)["message"],
            "copy": copy.as_ref().map(|a| json!({ "path": a.path, "managed": a.managed, "source": a.source })),
            "plainFile": plain,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
