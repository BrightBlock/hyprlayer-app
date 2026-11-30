//! The Lead's ask bar sending through the GPUI shell: the draft stays while the call is in
//! flight and clears when it lands. Needs `--features gpui`.
#![cfg(unix)] // windows: its stub agents are `#!/bin/sh` scripts

use std::time::Duration;

use gpui::Focusable as _;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub::GOAL_CLAUDE;
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);

fn lead(dump: &Value) -> &Value {
    &dump["shell"]["lead"]
}

#[test]
fn gpui_lead_ask() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", GOAL_CLAUDE);
    let mut j = Journey::new("gpui_lead_ask", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);

    j.step("the board's ask bar sends to the Lead and clears when the send lands");
    let row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    j.guard(
        "the board shows the Lead's dock",
        listed && docked,
        json!({}),
    );
    shell.nav(|n, window, cx| {
        if let Some((_, a)) = &n.lead_ask {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_LEAD");
    shell.key("enter");
    let d = shell.dump();
    let in_flight = lead(&d)["sending"] == json!(true) && lead(&d)["ask"] == json!("E2E_LEAD");
    j.guard(
        "while the send is in flight the draft stays and the bar reports it",
        in_flight,
        json!({ "ask": lead(&d)["ask"], "sending": lead(&d)["sending"] }),
    );
    let (sent, d) = shell.wait(LEAD_START, |d| {
        lead(d)["sending"] == json!(false) && lead(d)["ask"] == json!("")
    });
    j.guard(
        "the field clears once the send lands, with no error",
        sent && d["shell"]["toast"].is_null(),
        json!({ "ask": lead(&d)["ask"], "toast": d["shell"]["toast"] }),
    );
    let (started, d) = shell.wait(SETTLE, |d| lead(d)["session"].is_string());
    j.guard(
        "the Lead's session starts",
        started,
        json!({ "session": lead(&d)["session"].is_string() }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
