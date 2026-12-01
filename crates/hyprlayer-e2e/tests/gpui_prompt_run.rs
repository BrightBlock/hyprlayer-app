//! Running prompts against `goal_stub`'s claude: from the palette with an `{{input}}`, which starts
//! one general session in the empty agent tab, then by a prompt's own shortcut, which sends into
//! that session even right after its start. A held key runs its prompt once; a shortcut a command
//! owns, by default or by override, runs no prompt. Needs `--features gpui`.

use std::time::{Duration, Instant};

use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_core::Stage;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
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
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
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
            prompt("e2e-ping", "Ping", "Ping the session.", Some("mod+alt+u")),
            prompt(
                "e2e-hold",
                "Hold",
                "Look at {{input:what}}",
                Some("mod+alt+y"),
            ),
            prompt("e2e-shadow", "Shadow", "Never sent.", Some("mod+k")),
            prompt(
                "e2e-claimed",
                "Claimed",
                "Never sent either.",
                Some("mod+alt+o"),
            ),
        ];
        settings
            .keybindings
            .overrides
            .insert("pane.close".into(), Some("mod+alt+o".into()));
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
    // Ping has no variables, so it decides at once: mid-launch, before the desktop lists the session.
    shell.key(&keymap::keystroke("mod+alt+u", mac()));
    let tabs = session_tabs(&d);
    let session = tabs.first().map(|(_, key)| key.clone()).unwrap_or_default();
    j.alias(&session, "$SESSION");
    // The tab's own view, not just its spec, holds the session.
    let (bound, shown) = shell.wait(START, |d| d["session"]["id"] == session.as_str());
    let sessions = poll(START, || {
        let listed = sessions_in(&io, &client, &ws);
        (!listed.is_empty()).then_some(listed)
    })
    .unwrap_or_default();
    let first = poll(SETTLE, || user_lines(&sandbox, &session).into_iter().next());
    j.guard(
        "one general session reads the resolved text, and the empty agent tab now shows it",
        started
            && bound
            && sessions.len() == 1
            && sessions[0] == (session.clone(), Stage::General)
            && tabs == vec![("Review module: parser".to_string(), session.clone())]
            && first.as_deref() == Some(format!("Review parser on {branch}").as_str())
            && prompts(&d)["asking"].is_null(),
        json!({
            "last": prompts(&d)["last"],
            "tabs": tabs,
            "shown": shown["session"]["id"],
            "sent": first,
            "stages": sessions.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
        }),
    );

    j.step("a shortcut pressed right after the start sends into that session, not a new one");
    let (pinged, d) = shell.wait(START, |d| {
        prompts(d)["last"]["outcome"] == "sent" && prompts(d)["last"]["title"] == "Ping"
    });
    let lines = poll(SETTLE, || {
        let lines = user_lines(&sandbox, &session);
        (lines.len() >= 2).then_some(lines)
    })
    .unwrap_or_default();
    let after = sessions_in(&io, &client, &ws);
    j.guard(
        "the session's second user message is Ping's text, and there is still one session and one tab",
        pinged
            && lines.get(1).map(String::as_str) == Some("Ping the session.")
            && after.len() == 1
            && session_tabs(&d).len() == 1,
        json!({ "last": prompts(&d)["last"], "lines": lines, "tabs": session_tabs(&d) }),
    );

    j.step("the prompt's own shortcut sends into the focused live session");
    let runs = prompts(&d)["runs"].clone();
    shell.key(&keymap::keystroke("mod+alt+j", mac()));
    let (sent, d) = shell.wait(START, |d| {
        prompts(d)["last"]["outcome"] == "sent" && prompts(d)["last"]["title"] == "Status"
    });
    let status = format!("Summarize the state of {branch}.");
    let lines = poll(SETTLE, || {
        let lines = user_lines(&sandbox, &session);
        (lines.len() >= 3).then_some(lines)
    })
    .unwrap_or_default();
    let after = sessions_in(&io, &client, &ws);
    j.guard(
        "the session's next user message is the resolved text, and no second session starts",
        sent && lines.get(2) == Some(&status) && after.len() == 1 && session_tabs(&d).len() == 1,
        json!({
            "runsBefore": runs,
            "last": prompts(&d)["last"],
            "lines": lines,
        }),
    );

    j.step("a held shortcut runs its prompt once, and the next press runs it again");
    let before = prompts(&shell.dump())["runs"].clone();
    shell.key_held(&keymap::keystroke("mod+alt+j", mac()));
    let repeated = prompts(&shell.dump())["runs"].clone();
    shell.key(&keymap::keystroke("mod+alt+j", mac()));
    let pressed = prompts(&shell.dump())["runs"].clone();
    shell.wait(START, |_| user_lines(&sandbox, &session).len() >= 4);
    let lines = user_lines(&sandbox, &session);
    j.guard(
        "the OS's repeat runs nothing, and a fresh press sends Status again",
        repeated == before
            && pressed.as_u64() == before.as_u64().map(|n| n + 1)
            && lines.len() == 4
            && lines.get(3) == Some(&status),
        json!({ "runs": [before, repeated, pressed], "lines": lines.len() }),
    );
    // An input prompt's first press moves focus into its dialog, where the repeats then land.
    shell.key(&keymap::keystroke("mod+alt+y", mac()));
    let (asking, d) = shell.wait(SETTLE, |d| {
        prompts(d)["asking"]["name"] == "Hold" && painted(d, "prompt-args:run")
    });
    let asked = prompts(&d)["runs"].clone();
    shell.key_held(&keymap::keystroke("mod+alt+y", mac()));
    let d = shell.dump();
    let (held, still) = (
        prompts(&d)["runs"].clone(),
        prompts(&d)["asking"]["name"].clone(),
    );
    shell.click("prompt-args:cancel");
    shell.wait(SETTLE, |d| prompts(d)["asking"].is_null());
    j.guard(
        "a repeat that lands in the dialog the first press opened asks nothing again",
        asking && held == asked && still == "Hold",
        json!({ "runs": [asked, held], "asking": still }),
    );

    j.step("a shortcut a command owns runs the command, not the prompt");
    let before = prompts(&shell.dump())["runs"].clone();
    shell.chord("prompts.palette");
    let (palette, d) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["kind"] == "prompts");
    let unchanged = prompts(&d)["runs"] == before;
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    // The keymap follows `keybindings.overrides`, so Close Pane claims the keystroke.
    let dispatched = shell.key(&keymap::keystroke("mod+alt+o", mac()));
    let claimed = prompts(&shell.dump())["runs"].clone();
    let still = user_lines(&sandbox, &session).len();
    j.guard(
        "mod+k opens the palette, and Shadow never runs",
        palette && unchanged && still == 4,
        json!({ "runs": prompts(&d)["runs"], "messages": still }),
    );
    j.guard(
        "mod+alt+o, which an override gives Close Pane, dispatches the command and Claimed never runs",
        dispatched && claimed == before,
        json!({ "dispatched": dispatched, "runs": claimed }),
    );

    j.step("with a change in the worktree, the palette's Commit runs ws.commit");
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));
    std::fs::write(worktree.join("README.md"), "# demo\n\nMore.\n").expect("edit the readme");
    shell.click("changes-pane:changes");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "changes-commit"));
    shell.chord("prompts.palette");
    let (on, d) = shell.wait(SETTLE, |d| {
        let rows = &d["shell"]["overlay"]["rows"];
        rows[0]["key"] == "builtin:commit" && rows[0]["disabled"].is_null()
    });
    let builtins = json!([
        d["shell"]["overlay"]["rows"][0],
        d["shell"]["overlay"]["rows"][1]
    ]);
    shell.key("enter");
    let (opened, d) = shell.wait(START, |d| {
        d["shell"]["overlay"].is_null() && session_tabs(d).iter().any(|(t, _)| t == "Commit")
    });
    let tab = session_tabs(&d)
        .into_iter()
        .find(|(t, _)| t == "Commit")
        .map(|(_, key)| key)
        .unwrap_or_default();
    j.alias(&tab, "$COMMIT_SESSION");
    let commits: Vec<String> = poll(START, || {
        let commits: Vec<String> = sessions_in(&io, &client, &ws)
            .into_iter()
            .filter(|(_, stage)| *stage == Stage::Commit)
            .map(|(id, _)| id)
            .collect();
        (!commits.is_empty()).then_some(commits)
    })
    .unwrap_or_default();
    j.guard(
        "Commit is on once the change is listed, and Enter closes the palette and opens a Commit tab on the one commit-stage session the server started",
        listed && on && opened && commits == vec![tab.clone()],
        json!({ "builtins": builtins, "commits": commits }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
