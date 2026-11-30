//! Running prompts against `goal_stub`'s claude: from the palette with an `{{input}}`, which starts
//! one general session in the empty agent tab, then by the prompt's own shortcut, which sends into
//! that live session; a shortcut a command owns runs the command instead. Needs `--features gpui`.
#![cfg(unix)] // windows: its stub agent is a #!/bin/sh script

use std::time::{Duration, Instant};

use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_core::Stage;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::GOAL_CLAUDE;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);

fn prompts(dump: &Value) -> &Value {
    &dump["shell"]["prompts"]
}

/// The session tabs' (title, key).
fn session_tabs(dump: &Value) -> Vec<(String, String)> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .filter(|t| t["kind"] == "session" && t["key"].is_string())
        .map(|t| {
            (
                t["title"].as_str().unwrap_or_default().to_string(),
                t["key"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn sessions_in(io: &Io, client: &RpcClient, ws: &str) -> Vec<(String, Stage)> {
    io.handle()
        .block_on(client.list_active_sessions())
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.workstream.id == ws)
        .map(|a| (a.session.id, a.session.stage))
        .collect()
}

/// The text of each user message the stub read from stdin, in order.
fn user_lines(sandbox: &Sandbox, session: &str) -> Vec<String> {
    std::fs::read_to_string(
        sandbox
            .root
            .join("goal-control")
            .join(session)
            .join("stdin.log"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter(|line| line["type"] == "user")
    .filter_map(|line| line["message"]["content"].as_str().map(str::to_string))
    .collect()
}

fn poll<T>(within: Duration, mut read: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(found) = read() {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn prompt(id: &str, name: &str, body: &str, chord: Option<&str>) -> CustomPrompt {
    CustomPrompt {
        id: id.into(),
        name: name.into(),
        body: body.into(),
        chord: chord.map(str::to_string),
        ..CustomPrompt::default()
    }
}

#[test]
fn gpui_prompt_run() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", GOAL_CLAUDE);
    let mut j = Journey::new("gpui_prompt_run", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Prompt runs"));
    let ws = text(&created, "/item/id");
    let branch = text(&created, "/item/branch");
    j.alias(&branch, "$BRANCH");
    io.handle().block_on(async {
        let current = j
            .call(&client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings =
            serde_json::from_value(current).expect("decode the settings");
        settings.prompts.custom = vec![
            prompt(
                "e2e-review",
                "Review module",
                "Review {{input:which module}} on {{branch}}",
                None,
            ),
            prompt(
                "e2e-status",
                "Status",
                "Summarize the state of {{branch}}.",
                Some("mod+alt+j"),
            ),
            prompt("e2e-shadow", "Shadow", "Never sent.", Some("mod+k")),
        ];
        j.call(&client, Request::SetAppSettings { settings })
            .await
            .expect("set_app_settings");
    });
    let mut shell = Shell::open(&io, &sandbox);
    let row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &row)
    });
    shell.nav(|n, _, cx| n.open_workstream(&ws, cx));
    let (shown, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["shell"]["tabs"]["panes"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });

    j.step("a palette run asks for its input, then starts one general session in the empty tab");
    shell.chord("prompts.palette");
    shell.wait(SETTLE, |d| painted(d, "prompts-palette:input"));
    shell.type_text("which module");
    let (filtered, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 1 && r[0]["key"] == "custom:e2e-review")
    });
    let rows = d["shell"]["overlay"]["rows"].clone();
    shell.key("enter");
    let (asking, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"].is_null()
            && prompts(d)["asking"]["name"] == "Review module"
            && painted(d, "prompt-args:run")
    });
    let asked = prompts(&d)["asking"].clone();
    j.guard(
        "the query finds the prompt by its text, Enter closes the palette and the dialog asks its one input",
        listed
            && shown
            && filtered
            && asking
            && asked["fields"] == json!([{ "label": "which module", "value": "" }])
            && sessions_in(&io, &client, &ws).is_empty(),
        json!({ "rows": rows, "asking": asked }),
    );
    shell.type_text("parser");
    shell.wait(SETTLE, |d| {
        prompts(d)["asking"]["fields"][0]["value"] == "parser"
    });
    shell.click("prompt-args:run");
    let (started, d) = shell.wait(START, |d| {
        prompts(d)["last"]["outcome"] == "started" && !session_tabs(d).is_empty()
    });
    let sessions = sessions_in(&io, &client, &ws);
    let session = sessions
        .first()
        .map(|(id, _)| id.clone())
        .unwrap_or_default();
    j.alias(&session, "$SESSION");
    let tabs = session_tabs(&d);
    let first = poll(SETTLE, || user_lines(&sandbox, &session).into_iter().next());
    j.guard(
        "one general session reads the resolved text, and the empty agent tab now shows it",
        started
            && sessions.len() == 1
            && sessions[0].1 == Stage::General
            && tabs == vec![("Review module: parser".to_string(), session.clone())]
            && first.as_deref() == Some(format!("Review parser on {branch}").as_str())
            && prompts(&d)["asking"].is_null(),
        json!({
            "last": prompts(&d)["last"],
            "tabs": tabs,
            "sent": first,
            "stages": sessions.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
        }),
    );

    j.step("the prompt's own shortcut sends into the focused live session");
    let runs = prompts(&d)["runs"].clone();
    // The run reads the desktop's session list, so the chord waits for it, not the server's.
    let (live, _) = shell.wait(SETTLE, |d| {
        d["lists"]["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["key"] == session.as_str()))
    });
    shell.key(&keymap::keystroke("mod+alt+j", mac()));
    let (sent, d) = shell.wait(START, |d| {
        prompts(d)["last"]["outcome"] == "sent" && prompts(d)["last"]["title"] == "Status"
    });
    let lines = poll(SETTLE, || {
        let lines = user_lines(&sandbox, &session);
        (lines.len() >= 2).then_some(lines)
    })
    .unwrap_or_default();
    let after = sessions_in(&io, &client, &ws);
    j.guard(
        "the session's next user message is the resolved text, and no second session starts",
        live && sent
            && lines.get(1).map(String::as_str)
                == Some(format!("Summarize the state of {branch}.").as_str())
            && after.len() == 1
            && session_tabs(&d).len() == 1,
        json!({
            "runsBefore": runs,
            "last": prompts(&d)["last"],
            "lines": lines,
        }),
    );

    j.step("a shortcut a command owns runs the command, not the prompt");
    let before = prompts(&shell.dump())["runs"].clone();
    shell.chord("prompts.palette");
    let (palette, d) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["kind"] == "prompts");
    let unchanged = prompts(&d)["runs"] == before;
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    let still = user_lines(&sandbox, &session).len();
    j.guard(
        "mod+k opens the palette, and Shadow never runs",
        palette && unchanged && still == 2,
        json!({ "runs": prompts(&d)["runs"], "messages": still }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
