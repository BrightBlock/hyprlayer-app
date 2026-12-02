//! The ready card's validation variants (`ReadyForReviewCard.tsx`) and the review's Plan tab
//! (`PlanCoverage`) through the GPUI shell, against `goal_stub`'s claude: validate, validating in
//! a new agent, issues, Fix all (and its failed send), Accept, Skip and the subagent run, the validate tab's mapping,
//! the plan's coverage, Files grouped by plan task, and Ship's busy state. Needs
//! `--features gpui`.
#![cfg(unix)] // windows: the stub's checks are POSIX shell

use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use hyprlayer_core::runtime::reviews::SetReviewFileViewedRequest;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::session::model;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control, control_for};
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
/// Past `INLINE_GRACE_MS`, so a step that advanced on a failed send would have settled.
const GRACE: Duration = Duration::from_secs(7);
const REFUSED: &str = "The server refused the message.";
const FIX_ALL: &str = "Resolve these findings from the plan validation.";
const ISSUES: [&str; 4] = [
    "render() ignores the theme",
    "The theme cache never expires",
    "The docs skip the theme",
    "The theme flag is unnamed",
];

const PLAN: &str = "---\ntitle: Theme plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Theme plan\n\n## Phase 1: Theme\n\n### Changes Required\n\n- [ ] Render with the theme\n\
- [ ] Cache the theme\n\n### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists: `test -f counter.txt`\n\n\
#### Manual Verification:\n- [ ] The theme looks right\n\n\
## Phase 2: Docs\n\n### Changes Required\n\n- [ ] Document the theme\n";

const REPORT_ISSUES: &str = "## Validation Report: Theme plan\n\n\
### Automated Verification Results\n- Passed: test -f counter.txt\n\n\
### Potential Issues\n- render() ignores the theme\n- The theme cache never expires\n\
- The docs skip the theme\n- The theme flag is unnamed\n";
const SUMMARY_ISSUES: &str = r#"{"gate":"4 issues block the merge","checks":[{"text":"test -f counter.txt","outcome":"pass"}],"issues":["render() ignores the theme","The theme cache never expires","The docs skip the theme","The theme flag is unnamed"],"notes":[],"manual":["The theme looks right"]}"#;

/// The first turn tracks the plan's first task, then edits `counter.txt` under it.
const SCRIPT: &str = concat!(
    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu-todo","name":"TodoWrite","input":{"todos":[{"content":"Render with the theme","status":"in_progress","activeForm":"Rendering with the theme"}]}}]},"session_id":"{sid}"}"#,
    "\n",
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu-todo","content":"ok"}]},"session_id":"{sid}"}"#,
    "\n",
    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu-edit","name":"Edit","input":{"file_path":"counter.txt","old_string":"","new_string":"1"}}]},"session_id":"{sid}"}"#,
    "\n",
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu-edit","content":"ok"}]},"session_id":"{sid}"}"#,
    "\n",
);

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .collect()
}

/// Each tab `keep` picks, as its `tab:<pane>:<id>` tracker id.
fn tab_ids(dump: &Value, keep: impl Fn(&Value) -> bool) -> Vec<String> {
    let panes = dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten();
    panes
        .flat_map(|p| {
            let tabs = p["tabs"].as_array().into_iter().flatten();
            tabs.filter(|t| keep(t))
                .map(move |t| format!("tab:{}:{}", p["id"], t["id"]))
        })
        .collect()
}

fn view<'a>(dump: &'a Value, kind: &str) -> &'a Value {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == kind)
        .map_or(&Value::Null, |t| &t["view"])
}

/// The open session tab on `id`'s view.
fn session<'a>(dump: &'a Value, id: &str) -> &'a Value {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == "session" && t["key"] == id)
        .map_or(&Value::Null, |t| &t["view"])
}

fn card<'a>(dump: &'a Value, id: &str) -> &'a Value {
    &session(dump, id)["ready"]
}

fn phase<'a>(dump: &'a Value, id: &str) -> &'a Value {
    &session(dump, id)["readyPhase"]
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_string))
        .collect()
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["toast"]
}

/// Fails the next send, presses `button`, and reads the toast, then the step once the grace is out.
fn refused(shell: &mut Shell, session: &str, button: &str, title: &str) -> (bool, Value, Value) {
    model::FAIL_SENDS
        .lock()
        .expect("the send switch")
        .push("stale_transcript");
    let pressed = shell.click(button);
    let (toasted, d) = shell.wait(SETTLE, |d| toast(d)["message"] == title);
    let shown = toast(&d).clone();
    let before = phase(&d, session).clone();
    let (moved, d) = shell.wait(GRACE, |d| *phase(d, session) != before);
    (pressed && toasted && !moved, shown, d)
}

fn buttons(dump: &Value, id: &str) -> Vec<String> {
    strings(&card(dump, id)["buttons"])
}

/// The active pane's active tab, as (kind, key).
fn active(dump: &Value) -> (String, String) {
    let tabs = &dump["shell"]["tabs"];
    let pane = tabs["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["id"] == tabs["focused"]);
    let tab = pane.and_then(|p| {
        p["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["id"] == p["active"])
    });
    let field = |k: &str| {
        tab.and_then(|t| t[k].as_str())
            .unwrap_or_default()
            .to_string()
    };
    (field("kind"), field("key"))
}

/// The text of each user message the stub read from stdin, in order.
fn user_lines(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    std::fs::read_to_string(
        sandbox
            .root
            .join("goal-control")
            .join(session_id)
            .join("stdin.log"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter(|line| line["type"] == "user")
    .filter_map(|line| line["message"]["content"].as_str().map(str::to_string))
    .collect()
}

/// The workstream's validate sessions linked to `implement`, oldest first.
fn validations(io: &Io, client: &RpcClient, ws: &str, implement: &str) -> Vec<String> {
    let mut rows: Vec<_> = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.stage == Stage::Validate && s.parent_session_id.as_deref() == Some(implement))
        .collect();
    rows.sort_by(|a, b| a.started_at.total_cmp(&b.started_at));
    rows.into_iter().map(|s| s.id).collect()
}

/// Opens or focuses a session's tab from the status bar's sessions popover.
fn open_session(shell: &mut Shell, id: &str) -> bool {
    let row = format!("sessions:{id}");
    if !painted(&shell.dump(), "sessions-popover") {
        shell.click("status-sessions");
    }
    shell.wait(SETTLE, |d| painted(d, &row)).0
        && shell.click(&row)
        && shell
            .wait(SETTLE, |d| active(d) == ("session".into(), id.into()))
            .0
}

/// Focuses `id`'s tab, then clicks one of its card's controls once it is drawn.
fn press(shell: &mut Shell, session: &str, id: &str) -> bool {
    open_session(shell, session) && shell.wait(SETTLE, |d| painted(d, id)).0 && shell.click(id)
}

/// Selects the tab of `kind`, then closes it.
fn close_tab(shell: &mut Shell, kind: &str) -> bool {
    let ids = tab_ids(&shell.dump(), |t| t["kind"] == kind);
    ids.first()
        .is_some_and(|tab| shell.click(tab) && shell.chord("tab.close").1)
}

/// An implement session on the plan, started over RPC with no tab.
fn implement(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    ws: &str,
    plan: &str,
    alias: &str,
) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::Implement,
            String::new(),
            vec![plan.to_string()],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    j.alias(&session.id, alias);
    io.handle()
        .block_on(j.call(
            client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    session.id
}

fn review(dump: &Value) -> &Value {
    &dump["shell"]["review"]
}

const FOLDER_ORDER: [&str; 3] = ["a.txt", "counter.txt", "z.txt"];
const TASK_ORDER: [&str; 3] = ["counter.txt", "a.txt", "z.txt"];

fn paths(files: &Value) -> Vec<String> {
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().map(str::to_string))
        .collect()
}

/// Phase rows drop out once their tasks stand alone; `a.txt` and `z.txt` were never edited.
fn task_groups() -> Value {
    json!([
        { "key": "task:P1.1", "title": "Render with the theme", "detail": "Phase 1 · Theme · 1 file", "files": ["counter.txt"] },
        { "key": "task:P1.2", "title": "Cache the theme", "detail": "Phase 1 · Theme", "files": [] },
        { "key": "task:P2.1", "title": "Document the theme", "detail": "Phase 2 · Docs", "files": [] },
        { "key": "other", "title": "Other changes", "detail": null, "files": ["a.txt", "z.txt"] },
    ])
}

#[test]
fn gpui_ready_validate() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_ready_validate", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Ready me"));
    let ws = text(&created, "/item/id");
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));
    j.alias(&ws, "$WS");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan = shared.join("plans").join("theme.md");
    std::fs::create_dir_all(plan.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&plan, PLAN).expect("write the plan");
    let plan_path = plan.display().to_string();
    io.handle()
        .block_on(j.call(
            &client,
            Request::AttachWorkstreamDoc {
                id: ws.clone(),
                doc_path: plan_path.clone(),
                role: "plan".into(),
            },
        ))
        .expect("attach_workstream_doc");
    // Turn 1 ticks every box, so the plan's tasks are done once it ends.
    control(&sandbox, "tick-plan", &format!("{plan_path}\n1\n"));
    control(&sandbox, "hold", "");
    let first = implement(&mut j, &io, &client, &ws, &plan_path, "$IMPLEMENT");
    control_for(&sandbox, &first, "script", SCRIPT);

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("while the implement turn runs, the card waits on the build");
    let opened = open_session(&mut shell, &first);
    let (waiting, d) = shell.wait(START, |d| *phase(d, &first) == "waiting");
    j.guard(
        "the implement tab shows no card while its plan isn't built",
        opened && waiting && card(&d, &first).is_null() && !painted(&d, "ready"),
        json!({ "phase": phase(&d, &first), "card": card(&d, &first) }),
    );

    j.step("once the build ends, the card offers validation");
    clear(&sandbox, "hold");
    control(&sandbox, "release", "");
    let (choosing, d) = shell.wait(START, |d| {
        card(d, &first)["phase"] == "choosing" && painted(d, "ready-validate-agent")
    });
    // Only the first turn runs the script.
    clear(&sandbox, &format!("{first}/script"));
    let c = card(&d, &first);
    j.guard(
        "Validate the plan names the plan, with a new agent, a subagent, Skip and Implement until validated",
        choosing
            && c["title"] == "Theme plan"
            && painted(&d, "ready")
            && buttons(&d, &first)
                == [
                    "ready-validate-agent",
                    "ready-validate-inline",
                    "ready-validate-skip",
                    "ready-implement-until-validated",
                ]
            && strings(&c["enabled"]) == buttons(&d, &first),
        json!({ "card": c }),
    );

    j.step("Implement until validated opens the goal sheet with a validation check");
    let pressed = press(&mut shell, &first, "ready-implement-until-validated");
    let (sheet, d) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let g = view(&d, "goal");
    j.guard(
        "the sheet starts from the plan with Validation on, in the implement session",
        pressed
            && sheet
            && g["source"] == "plan"
            && g["withValidation"] == true
            && g["runIn"]["mode"] == "this",
        json!({ "source": g["source"], "withValidation": g["withValidation"], "runIn": g["runIn"]["mode"] }),
    );
    let closed = close_tab(&mut shell, "goal");

    j.step("Validate in new agent starts a linked validate session, and its tab shows no card");
    control_for(&sandbox, "validate", "hold", "");
    control(&sandbox, "hold-summary", "");
    control(&sandbox, "validation-report", REPORT_ISSUES);
    let pressed = press(&mut shell, &first, "ready-validate-agent");
    let (started, _) = shell.wait(START, |_| validations(&io, &client, &ws, &first).len() == 1);
    let validate = validations(&io, &client, &ws, &first)
        .first()
        .cloned()
        .unwrap_or_default();
    j.alias(&validate, "$VALIDATE_1");
    let (focused, d) = shell.wait(SETTLE, |d| {
        active(d) == ("session".into(), validate.clone()) && *phase(d, &validate) == "validating"
    });
    j.guard(
        "the validate tab opens, maps to the implement session's validating step, and hides its card",
        closed && pressed && started && focused && card(&d, &validate).is_null(),
        json!({ "active": active(&d).0, "phase": phase(&d, &validate), "card": card(&d, &validate) }),
    );

    j.step("the implement tab says it's validating in a new agent, and Open reaches that tab");
    let back = open_session(&mut shell, &first);
    let (validating, d) = shell.wait(SETTLE, |d| {
        card(d, &first)["phase"] == "validating" && painted(d, "ready-validate-open")
    });
    let shown = buttons(&d, &first);
    let opened = shell.click("ready-validate-open");
    let (reached, _) = shell.wait(SETTLE, |d| {
        active(d) == ("session".into(), validate.clone())
    });
    j.guard(
        "one line with Open, which focuses the validate session's tab",
        back && validating && shown == ["ready-validate-open"] && opened && reached,
        json!({ "buttons": shown }),
    );

    j.step("while the summary is out, there is no card");
    clear(&sandbox, "validate/hold");
    control(&sandbox, "release", "");
    let held_file = sandbox.root.join("goal-control/summary-held");
    let (held, _) = shell.wait(START, |_| held_file.is_file());
    let (summarizing, d) = shell.wait(SETTLE, |d| *phase(d, &first) == "summarizing");
    j.guard(
        "the implement tab's card steps aside while summarizing",
        held && summarizing && card(&d, &first).is_null(),
        json!({ "phase": phase(&d, &first), "card": card(&d, &first) }),
    );

    j.step("the summary's issues show on the card, in both tabs");
    control(&sandbox, "validation-summary", SUMMARY_ISSUES);
    clear(&sandbox, "hold-summary");
    control(&sandbox, "release", "");
    let (issues, d) = shell.wait(SETTLE, |d| {
        card(d, &first)["phase"] == "issues" && card(d, &validate)["phase"] == "issues"
    });
    let c = card(&d, &first);
    j.guard(
        "Validation found 4 issues: the first three, a more line, Fix all, Fix until met and Accept",
        issues
            && c["heading"] == "Validation found 4 issues"
            && c["findings"] == json!(ISSUES[..3])
            && c["more"] == "1 more issue"
            && buttons(&d, &first) == ["ready-fix-all", "ready-fix-until-met", "ready-accept"]
            && strings(&c["enabled"]) == buttons(&d, &first)
            && card(&d, &validate)["inValidateTab"] == true
            && card(&d, &validate)["findings"] == c["findings"],
        json!({ "card": c, "validateTab": card(&d, &validate) }),
    );

    j.step("Fix until met opens the goal sheet on the findings");
    let pressed = press(&mut shell, &first, "ready-fix-until-met");
    let (sheet, d) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let g = view(&d, "goal");
    j.guard(
        "the sheet starts from the validation, carrying every finding",
        pressed && sheet && g["source"] == "validation" && g["findings"] == json!(ISSUES),
        json!({ "source": g["source"], "findings": g["findings"] }),
    );
    let closed = close_tab(&mut shell, "goal");

    j.step("a Fix all whose send fails says Fix didn't start, and the step stays on its issues");
    let before = user_lines(&sandbox, &first).len();
    let focused =
        open_session(&mut shell, &first) && shell.wait(SETTLE, |d| painted(d, "ready-fix-all")).0;
    let (held, shown, d) = refused(&mut shell, &first, "ready-fix-all", "Fix didn't start");
    j.guard(
        "the toast names the refusal, no fix goes out, and the card keeps its issues past the grace",
        focused
            && held
            && shown["body"] == REFUSED
            && shown["bad"] == true
            && *phase(&d, &first) == "issues"
            && card(&d, &first)["phase"] == "issues"
            && buttons(&d, &first).contains(&"ready-fix-all".to_string())
            && user_lines(&sandbox, &first).len() == before,
        json!({
            "toast": { "message": shown["message"], "body": shown["body"] },
            "phase": phase(&d, &first),
            "card": card(&d, &first)["phase"],
            "streaming": session(&d, &first)["streaming"],
        }),
    );

    j.step("Fix all sends every finding to the implement chat, and the card steps aside while it fixes");
    control_for(&sandbox, &first, "hold", "");
    let before = user_lines(&sandbox, &first).len();
    let pressed = press(&mut shell, &first, "ready-fix-all");
    shell.wait(START, |_| user_lines(&sandbox, &first).len() > before);
    let sent = user_lines(&sandbox, &first)
        .get(before)
        .cloned()
        .unwrap_or_default();
    let (fixing, d) = shell.wait(SETTLE, |d| *phase(d, &first) == "fixing");
    let hidden = card(&d, &first).is_null();
    clear(&sandbox, &format!("{first}/hold"));
    control(&sandbox, "release", "");
    let (offered, _) = shell.wait(START, |d| card(d, &first)["phase"] == "choosing");
    j.guard(
        "the fix prompt carries all four findings, no card while fixing, then the choice returns",
        closed
            && pressed
            && sent.starts_with(FIX_ALL)
            && ISSUES.iter().all(|i| sent.contains(&format!("- {i}")))
            && fixing
            && hidden
            && offered,
        json!({ "fixPrompt": sent.starts_with(FIX_ALL), "fixing": fixing, "hidden": hidden, "offered": offered }),
    );

    j.step("Accept on the validate tab's card settles the step, and the card turns to Ready for review");
    let pressed = press(&mut shell, &first, "ready-validate-agent");
    let (second, _) = shell.wait(START, |_| validations(&io, &client, &ws, &first).len() == 2);
    let validate_2 = validations(&io, &client, &ws, &first)
        .get(1)
        .cloned()
        .unwrap_or_default();
    j.alias(&validate_2, "$VALIDATE_2");
    let (issues, _) = shell.wait(START, |d| {
        active(d) == ("session".into(), validate_2.clone())
            && card(d, &validate_2)["phase"] == "issues"
            && painted(d, "ready-accept")
    });
    let accepted = shell.click("ready-accept");
    let (review_card, d) = shell.wait(SETTLE, |d| {
        card(d, &validate_2)["phase"] == "review" && card(d, &first)["phase"] == "review"
    });
    let c = card(&d, &first);
    j.guard(
        "Ready for review in both tabs, with Review changes and Ship",
        pressed
            && second
            && issues
            && accepted
            && review_card
            && c["title"] == "Theme plan"
            && c["files"] == 1
            && painted(&d, "ready-review")
            && painted(&d, "ready-ship"),
        json!({ "card": c }),
    );

    j.step("the review's Plan tab maps the plan's tasks to the files they changed");
    std::fs::write(worktree.join("a.txt"), "a\n").expect("write a second file");
    std::fs::write(worktree.join("z.txt"), "z\n").expect("write a third file");
    let reviewed = shell.click("ready-review");
    let (loaded, _) = shell.wait(SETTLE, |d| {
        review(d)["loaded"] == true
            && review(d)["files"].as_array().map(Vec::len) == Some(3)
            && painted(d, "review-tab:plan")
    });
    let counter = io
        .handle()
        .block_on(client.get_review(ws.clone()))
        .ok()
        .and_then(|r| r.files.files.into_iter().find(|f| f.path == "counter.txt"));
    let marked = counter.is_some_and(|f| {
        io.handle()
            .block_on(client.set_review_file_viewed(SetReviewFileViewedRequest {
                workstream_id: ws.clone(),
                path: f.path,
                content_oid: f.content_oid,
                viewed: true,
            }))
            .is_ok()
    });
    let tabbed = shell.click("review-tab:plan");
    let (coverage, d) = shell.wait(SETTLE, |d| {
        review(d)["tab"] == "plan"
            && painted(d, "review-plan")
            && review(d)["plan"]["phases"][0]["tasks"][0]["files"][0]["viewed"] == true
    });
    let p = &review(&d)["plan"];
    let phase_1 = &p["phases"][0];
    j.guard(
        "two phase cards; the tracked task holds counter.txt, viewed; the others say no code changed; criteria grouped",
        reviewed
            && loaded
            && marked
            && tabbed
            && coverage
            && review(&d)["planTab"] == "Plan 5/5"
            && phase_1["title"] == "Phase 1 · Theme"
            && p["phases"][1]["title"] == "Phase 2 · Docs"
            && phase_1["tasks"][0]["title"] == "Render with the theme"
            && phase_1["tasks"][0]["files"] == json!([{ "path": "counter.txt", "viewed": true }])
            && phase_1["tasks"][1]["files"] == json!([])
            && p["phases"][1]["tasks"][0]["files"] == json!([])
            && phase_1["criteria"]
                == json!([
                    { "label": "Automated", "rows": [{ "title": "Counter file exists: test -f counter.txt", "checked": true }] },
                    { "label": "Manual", "rows": [{ "title": "The theme looks right", "checked": true }] },
                ])
            && painted(&d, "review-plan-chip:task:P1.1:counter.txt")
            && painted(&d, "review-plan-chip:task:P1.1:counter.txt:viewed")
            && painted(&d, "review-plan-empty:task:P1.2"),
        json!({ "planTab": review(&d)["planTab"], "plan": p }),
    );
    let chipped = shell.click("review-plan-chip:task:P1.1:counter.txt");
    let (selected, d) = shell.wait(SETTLE, |d| {
        review(d)["tab"] == "files" && review(d)["selected"] == "counter.txt"
    });
    j.guard(
        "a chip opens its file in Files",
        chipped && selected,
        json!({ "tab": review(&d)["tab"], "selected": review(&d)["selected"] }),
    );

    j.step("with tracked tasks, Files offers Group by, on Folder");
    let (offered, d) = shell.wait(SETTLE, |d| {
        painted(d, "review-group-by:task") && painted(d, "review-group-by:folder")
    });
    j.guard(
        "the toggle shows on Folder, and the tree walks root files by path",
        offered && review(&d)["groupBy"] == "folder" && paths(&review(&d)["files"]) == FOLDER_ORDER,
        json!({ "groupBy": review(&d)["groupBy"], "groups": review(&d)["groups"] }),
    );

    j.step("Plan task groups the files under the plan's tasks");
    let grouped = shell.click("review-group-by:task");
    let (by_task, d) = shell.wait(SETTLE, |d| review(d)["groupBy"] == "task");
    j.guard(
        "a group per task with its phase line and count, empty tasks say so, the rest is Other changes",
        grouped
            && by_task
            && review(&d)["groups"] == task_groups()
            && paths(&review(&d)["files"]) == TASK_ORDER
            && painted(&d, "review-group:task:P1.1")
            && painted(&d, "review-group-empty:task:P1.2")
            && painted(&d, "review-group:other"),
        json!({ "groups": review(&d)["groups"] }),
    );
    let next_from_a = |shell: &mut Shell| {
        let picked = shell.click("review-file:a.txt")
            && shell.wait(SETTLE, |d| review(d)["selected"] == "a.txt").0;
        let stepped = picked && shell.click("review-next-file");
        let (_, d) = shell.wait(SETTLE, |d| review(d)["selected"] != "a.txt");
        (stepped, review(&d)["selected"].clone())
    };
    let (stepped, next) = next_from_a(&mut shell);
    j.guard(
        "next file walks by task: Other changes' a.txt goes on to z.txt",
        stepped && next == "z.txt",
        json!({ "next": next }),
    );

    j.step("Folder puts the folder tree and its walk back");
    let folded = shell.click("review-group-by:folder");
    let (by_folder, d) = shell.wait(SETTLE, |d| review(d)["groupBy"] == "folder");
    let groups = review(&d)["groups"].clone();
    let (stepped, next) = next_from_a(&mut shell);
    j.guard(
        "one root group in path order, and a.txt's next is counter.txt",
        folded
            && by_folder
            && groups
                == json!([{ "key": "", "title": null, "detail": null, "files": FOLDER_ORDER }])
            && stepped
            && next == "counter.txt",
        json!({ "groups": groups, "next": next }),
    );

    j.step("the choice is the workstream's: another starts on Folder, this one keeps Plan task");
    let chose = shell.click("review-group-by:task")
        && shell.wait(SETTLE, |d| review(d)["groupBy"] == "task").0;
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
    let (elsewhere, d) = shell.wait(SETTLE, |d| {
        review(d)["workstream"] == json!(other) && review(d)["loaded"] == true
    });
    let other_by = review(&d)["groupBy"].clone();
    let untracked = !painted(&d, "review-group-by:task");
    let returned = shell.click(&row)
        && shell
            .wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws))
            .0
        && shell.chord("ws.review").1;
    let (kept, d) = shell.wait(SETTLE, |d| {
        review(d)["workstream"] == json!(ws) && review(d)["groups"] == task_groups()
    });
    j.guard(
        "the new workstream's review is on Folder with no toggle; back here, Plan task's groups return",
        chose
            && left
            && elsewhere
            && other_by == "folder"
            && untracked
            && returned
            && kept
            && review(&d)["groupBy"] == "task",
        json!({ "other": other_by, "groupBy": review(&d)["groupBy"] }),
    );

    j.step("the card's Ship shows busy while a ship starts");
    let back = shell.click("review-back");
    let focused = back && open_session(&mut shell, &first);
    let (ready, _) = shell.wait(SETTLE, |d| {
        painted(d, "ready-ship") && d["shell"]["changes"]["ship"]["ready"] == true
    });
    let checked =
        shell.click("ready-ship") && shell.wait(SETTLE, |d| painted(d, "ship-check-ship")).0;
    shell.link().stalled.store(true, Relaxed);
    let shipped = shell.click("ship-check-ship");
    let (busy, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == true && painted(d, "ready-ship:spinner")
    });
    shell.link().stalled.store(false, Relaxed);
    let (done, _) = shell.wait(START, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == false && !painted(d, "ready-ship:spinner")
    });
    j.guard(
        "Ship draws its spinner until the Ship session has started",
        focused && ready && checked && shipped && busy && done,
        json!({ "ship": d["shell"]["changes"]["ship"] }),
    );

    j.step("Validate as subagent sends /validate_plan to the implement chat");
    let second_implement = implement(&mut j, &io, &client, &ws, &plan_path, "$IMPLEMENT_2");
    let opened = open_session(&mut shell, &second_implement);
    let (choosing, _) = shell.wait(START, |d| {
        card(d, &second_implement)["phase"] == "choosing" && painted(d, "ready-validate-inline")
    });
    let before = user_lines(&sandbox, &second_implement).len();
    let (held, shown, d) = refused(
        &mut shell,
        &second_implement,
        "ready-validate-inline",
        "Validation didn't start",
    );
    j.guard(
        "a refused send says Validation didn't start, and the card still offers validation past the grace",
        opened
            && choosing
            && held
            && shown["body"] == REFUSED
            && *phase(&d, &second_implement) == "choosing"
            && card(&d, &second_implement)["phase"] == "choosing"
            && user_lines(&sandbox, &second_implement).len() == before,
        json!({
            "toast": { "message": shown["message"], "body": shown["body"] },
            "phase": phase(&d, &second_implement),
            "card": card(&d, &second_implement)["phase"],
            "streaming": session(&d, &second_implement)["streaming"],
        }),
    );

    j.step("pressed again, it sends /validate_plan to the implement chat");
    let pressed = shell.click("ready-validate-inline");
    shell.wait(START, |_| {
        user_lines(&sandbox, &second_implement).len() > before
    });
    let asked = user_lines(&sandbox, &second_implement)
        .get(before)
        .cloned()
        .unwrap_or_default();
    j.guard(
        "the implement chat's next turn is /validate_plan for this plan",
        pressed && asked.contains("/validate_plan") && asked.contains(&plan_path),
        json!({ "validatePlan": asked.contains("/validate_plan"), "namesPlan": asked.contains(&plan_path) }),
    );

    j.step("Skip settles the step, and the card turns to Ready for review");
    let third = implement(&mut j, &io, &client, &ws, &plan_path, "$IMPLEMENT_3");
    let opened = open_session(&mut shell, &third);
    let (choosing, _) = shell.wait(START, |d| {
        card(d, &third)["phase"] == "choosing" && painted(d, "ready-validate-skip")
    });
    let skipped = shell.click("ready-validate-skip");
    let (reviewing, d) = shell.wait(SETTLE, |d| card(d, &third)["phase"] == "review");
    j.guard(
        "Skip leaves no validation, and the card offers Review changes and Ship",
        opened && choosing && skipped && reviewing && *phase(&d, &third) == "skipped",
        json!({ "phase": phase(&d, &third), "card": card(&d, &third) }),
    );

    j.step("the sessions end");
    let failures = io.handle().block_on(async {
        let mut failures = Vec::new();
        for active in client.list_active_sessions().await.unwrap_or_default() {
            if active.workstream.id == ws {
                if let Err(e) = client.kill_session(active.session.id).await {
                    failures.push(format!("kill_session: {}", e.code));
                }
            }
        }
        failures
    });
    j.guard(
        "every session ended",
        failures.is_empty(),
        json!({ "failures": failures }),
    );

    shell.quit();
    let stopped = io.handle().block_on(server.shutdown(&client));
    j.guard(
        "the server shuts down cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code() }),
    );
    j.finish();
}
