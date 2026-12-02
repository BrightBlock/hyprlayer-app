//! The review of a workstream whose implement session has no tab (`useImplementSession`'s
//! restore): the inline plan's Plan tab, Files' Group by, a new tab's suggested doc from that
//! session's writes, and the session let go once another workstream's review takes the place.
//! Needs `--features gpui`.
#![cfg(unix)] // windows: the stub's checks are POSIX shell

use std::time::{Duration, Instant};

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
const PLAN: &str =
    "# Theme plan\n\n## Phase 1: Theme\n\n- [ ] Render with the theme\n- [ ] Cache the theme\n";

/// Presents the plan inline, works its first task on counter.txt, and writes a research doc.
fn script(research: &str) -> String {
    let tool = |id: &str, name: &str, input: Value| {
        [
            json!({
                "type": "assistant",
                "message": { "role": "assistant", "content": [{
                    "type": "tool_use", "id": id, "name": name, "input": input,
                }]},
                "session_id": "{sid}",
            }),
            json!({
                "type": "user",
                "message": { "role": "user", "content": [{
                    "type": "tool_result", "tool_use_id": id, "content": "ok",
                }]},
                "session_id": "{sid}",
            }),
        ]
    };
    [
        tool("toolu-plan", "ExitPlanMode", json!({ "plan": PLAN })),
        tool(
            "toolu-todo",
            "TodoWrite",
            json!({ "todos": [{ "content": "Render with the theme", "status": "in_progress", "activeForm": "Rendering" }] }),
        ),
        tool(
            "toolu-edit",
            "Edit",
            json!({ "file_path": "counter.txt", "old_string": "", "new_string": "1" }),
        ),
        tool(
            "toolu-doc",
            "Write",
            json!({ "file_path": research, "content": "# notes\n" }),
        ),
    ]
    .concat()
    .iter()
    .map(|line| format!("{line}\n"))
    .collect()
}

fn review(dump: &Value) -> &Value {
    &dump["shell"]["review"]
}

fn live(dump: &Value, id: &str) -> bool {
    dump["shell"]["liveSessions"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|i| i == id))
}

fn session_tab(dump: &Value, id: &str) -> bool {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
    .any(|t| t["kind"] == "session" && t["key"] == id)
}

fn idle(io: &Io, client: &RpcClient, ws: &str, id: &str) -> bool {
    io.handle()
        .block_on(client.list_sessions(ws.to_string()))
        .unwrap_or_default()
        .iter()
        .any(|s| s.id == id && !s.working)
}

fn pick_mode(shell: &mut Shell, mode: &str) -> bool {
    let row = format!("composer:mode:{mode}");
    shell.click("composer:mode") && shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

#[test]
fn gpui_review_restore() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_review_restore", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Restore me"));
    let ws = text(&created, "/item/id");
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));
    j.alias(&ws, "$WS");
    let research = sandbox
        .root
        .join("thoughts/shared/research/2026-01-01-theme.md");
    std::fs::create_dir_all(research.parent().expect("a research dir")).expect("create it");
    std::fs::write(&research, "# notes\n").expect("write the research doc");
    let research = research.display().to_string();
    control(&sandbox, "script", &script(&research));

    j.step("an implement session presents its plan inline and works on counter.txt, with no tab");
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::Implement,
            "Build the theme".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    let implement = session.id;
    j.alias(&implement, "$IMPLEMENT");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: implement.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    let deadline = Instant::now() + START;
    while !idle(&io, &client, &ws, &implement) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let ended = io
        .handle()
        .block_on(client.kill_session(implement.clone()))
        .is_ok();
    std::fs::write(worktree.join("counter.txt"), "1\n").expect("write counter.txt");
    std::fs::write(worktree.join("a.txt"), "a\n").expect("write a.txt");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (shown, d) = shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws));
    j.guard(
        "the workstream opens with no tab on the implement session",
        ended && shown && !session_tab(&d, &implement),
        json!({ "ended": ended, "tab": session_tab(&d, &implement) }),
    );

    j.step("the review restores the session: the Plan tab lists the inline plan's tasks");
    let opened = shell.chord("ws.review").1;
    let (loaded, _) = shell.wait(SETTLE, |d| {
        review(d)["loaded"] == true && painted(d, "review-tab:plan")
    });
    let tabbed = shell.click("review-tab:plan");
    let (planned, d) = shell.wait(SETTLE, |d| {
        review(d)["plan"]["phases"][0]["tasks"][0]["files"]
            .as_array()
            .is_some_and(|f| !f.is_empty())
    });
    let p = &review(&d)["plan"];
    j.guard(
        "Phase 1's tasks, the tracked one holding counter.txt, with the session restored and still no tab",
        opened
            && loaded
            && tabbed
            && planned
            && review(&d)["planTab"] == "Plan 0/2"
            && p["phases"][0]["title"] == "Phase 1 · Theme"
            && p["phases"][0]["tasks"][0]["title"] == "Render with the theme"
            && p["phases"][0]["tasks"][0]["files"] == json!([{ "path": "counter.txt", "viewed": false }])
            && p["phases"][0]["tasks"][1]["files"] == json!([])
            && live(&d, &implement)
            && !session_tab(&d, &implement),
        json!({ "planTab": review(&d)["planTab"], "plan": p, "restored": live(&d, &implement) }),
    );

    j.step("Files offers Group by, and Plan task groups by the restored session's tasks");
    let filed = shell.click("review-tab:files");
    let (offered, _) = shell.wait(SETTLE, |d| painted(d, "review-group-by:task"));
    let grouped = offered && shell.click("review-group-by:task");
    let (by_task, d) = shell.wait(SETTLE, |d| review(d)["groupBy"] == "task");
    let groups = review(&d)["groups"].clone();
    j.guard(
        "the toggle shows, and counter.txt sits under its task with a.txt in Other changes",
        filed
            && offered
            && grouped
            && by_task
            && groups
                == json!([
                    { "key": "task:P1.1", "title": "Render with the theme", "detail": "Phase 1 · Theme · 1 file", "files": ["counter.txt"] },
                    { "key": "task:P1.2", "title": "Cache the theme", "detail": "Phase 1 · Theme", "files": [] },
                    { "key": "other", "title": "Other changes", "detail": null, "files": ["a.txt"] },
                ]),
        json!({ "groups": groups }),
    );

    let held = live(&d, &implement);

    j.step("a new tab in plan mode suggests the doc the restored session wrote");
    let back = shell.click("review-back");
    let fresh = back && shell.chord("tab.new").1;
    let planning = fresh && pick_mode(&mut shell, "plan");
    let chip = format!("doc-suggested:{research}");
    let (suggested, d) = shell.wait(SETTLE, |d| painted(d, &chip));
    j.guard(
        "the research doc is Suggested, though no tab shows the session that wrote it",
        planning && suggested && !session_tab(&d, &implement),
        json!({ "suggested": suggested }),
    );

    j.step("another workstream's review lets the session go");
    let other = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Other me"));
    let other = text(&other, "/item/id");
    j.alias(&other, "$WS_2");
    let other_row = format!("workstreams:{other}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &other_row));
    let left = listed
        && shell.click(&other_row)
        && shell
            .wait(SETTLE, |d| {
                d["shell"]["route"]["workstream"] == json!(other)
            })
            .0
        && shell.chord("ws.review").1;
    let (released, d) = shell.wait(SETTLE, |d| {
        review(d)["workstream"] == json!(other) && !live(d, &implement)
    });
    j.guard(
        "the first workstream's implement session is no longer held",
        held && left && released,
        json!({ "held": live(&d, &implement) }),
    );

    j.finish();
}
