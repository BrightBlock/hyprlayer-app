//! The aside's Plan panel validation steps (`LifecycleSteps`) through the GPUI shell, against
//! `goal_stub`'s claude and the stub `gh`: waiting on the build, the validate choice, a run in a
//! new agent, its summary, issues and Fix with agent, the summary's fallback, a pass, and the PR
//! stages, with starts that outlive their tab, failing reads and a steps file it can't fully read.
//! Needs `--features gpui`.
#![cfg(unix)] // windows: the stub's checks are POSIX shell

use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::models::review::ReviewVerdict;
use hyprlayer_core::runtime::reviews::SubmitReviewRequest;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::review::flow::FAIL_VALIDATE_STARTS;
use hyprlayer_desktop::features::review::reads::{FAILED_READS, FAIL_READS};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::tabs::tree::{Dir, TabSpec, SESSION};
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::fake_gh::{self, set_pr, FakePr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control, control_for};
use hyprlayer_e2e::plans::{plan_session, shared_thoughts};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
const FIX_ALL: &str = "Resolve these findings from the plan validation.";
const ISSUE_A: &str = "render() ignores the theme";
const ISSUE_B: &str = "The theme cache never expires";

const PLAN: &str = "---\ntitle: Theme plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Theme plan\n\n## Phase 1: Theme\n\n### Changes Required\n\n- [ ] Render with the theme\n\n\
### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists: `test -f counter.txt`\n\n\
#### Manual Verification:\n- [ ] The theme looks right\n";

const REPORT_ISSUES: &str = "## Validation Report: Theme plan\n\n\
### Automated Verification Results\n- Passed: test -f counter.txt\n\n\
### Potential Issues\n- render() ignores the theme\n- The theme cache never expires\n";
const SUMMARY_ISSUES: &str = r#"{"gate":"2 issues block the merge","checks":[{"text":"test -f counter.txt","outcome":"pass"},{"text":"cargo fmt","outcome":"pass"},{"text":"cargo clippy","outcome":"pass"},{"text":"unit tests","outcome":"pass"},{"text":"e2e tier","outcome":"pass"},{"text":"lint","outcome":"pass"}],"issues":["render() ignores the theme","The theme cache never expires"],"notes":["The theme file was already large"],"manual":["The theme looks right"]}"#;
const REPORT_FALLBACK: &str = "## Validation Report: Theme plan\n\n\
### Automated Verification Results\n- Passed: test -f counter.txt\n- Failed: widget tests\n\n\
### Potential Issues\n- render() ignores the theme\n";
const REPORT_CLEAN: &str = "## Validation Report: Theme plan\n\n\
### Automated Verification Results\n- Passed: test -f counter.txt\n\n\
### Potential Issues\n- None\n";
const SUMMARY_CLEAN: &str = r#"{"gate":"PASS","checks":[{"text":"test -f counter.txt","outcome":"pass"}],"issues":[],"notes":[],"manual":[]}"#;
/// Another build's steps: one entry this one reads, one it can't.
const STEPS_SEED: &str = r#"{"hosts":{"elsewhere":{"byImplement":{"kept":{"kind":"skipped"},"newer":{"kind":"from_a_newer_build"}}}}}"#;
const DROPPED: &str = "The implementation chat couldn't be resumed.";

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
    if kind == "plan" {
        return &dump["shell"]["aside"]["plan"];
    }
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == kind)
        .map_or(&Value::Null, |t| &t["view"])
}

/// The parsed key of the first tab of `kind`, which a goal tab's request is.
fn tab_key(dump: &Value, kind: &str) -> Option<Value> {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == kind)
        .and_then(|t| serde_json::from_str(t["key"].as_str()?).ok())
}

fn lifecycle(dump: &Value) -> &Value {
    &view(dump, "plan")["lifecycle"]
}

fn buttons(dump: &Value) -> Vec<String> {
    lifecycle(dump)["buttons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_string))
        .collect()
}

fn has(dump: &Value, id: &str) -> bool {
    buttons(dump).iter().any(|b| b == id)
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

fn working(io: &Io, client: &RpcClient, ws: &str, session: &str) -> bool {
    io.handle()
        .block_on(client.list_sessions(ws.to_string()))
        .unwrap_or_default()
        .iter()
        .any(|s| s.id == session && s.working)
}

/// Selects the tab of `kind`, then closes it.
fn close_tab(shell: &mut Shell, kind: &str) -> bool {
    let ids = tab_ids(&shell.dump(), |t| t["kind"] == kind);
    ids.first()
        .is_some_and(|tab| shell.click(tab) && shell.chord("tab.close").1)
}

fn focus_plan(shell: &mut Shell) -> bool {
    let ids = tab_ids(&shell.dump(), |t| {
        t["kind"] == "session" && t["title"] == "Implement"
    });
    ids.first().is_some_and(|tab| shell.click(tab))
        && shell.wait(SETTLE, |d| painted(d, "aside-view:plan")).0
        && shell.click("aside-view:plan")
}

/// Leaves the Plan panel and drops it, which the aside alone does only for another plan.
fn drop_plan_panel(shell: &mut Shell) -> bool {
    shell.click("aside-view:changes") && shell.nav(|n, _, _| n.plan_aside.take().is_some())
}

/// Shows the Plan panel, then clicks one of its controls once it is drawn.
fn press(shell: &mut Shell, id: &str) -> bool {
    focus_plan(shell) && shell.wait(SETTLE, |d| painted(d, id)).0 && shell.click(id)
}

/// `press` from the keyboard: a click on the steps' padding, Tab to the control, then Space.
fn press_by_keys(shell: &mut Shell, id: &str) -> bool {
    let shown = focus_plan(shell) && shell.wait(SETTLE, |d| painted(d, id)).0;
    let at = buttons(&shell.dump()).iter().position(|b| b == id);
    let Some((at, body)) = at.zip(shell.bounds_of("lifecycle-body")) else {
        return false;
    };
    shell.click_at(body.origin + gpui::point(gpui::px(6.), gpui::px(6.)));
    (0..=at).for_each(|_| {
        shell.key("tab");
    });
    shell.press_key("space");
    shown
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["toast"]
}

/// The kind of `implement`'s step in the steps file, under any host.
fn recorded(file: &Path, implement: &str) -> Option<String> {
    let raw: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let hosts = raw["hosts"].as_object()?;
    hosts.values().find_map(|h| {
        h["byImplement"][implement]["kind"]
            .as_str()
            .map(str::to_string)
    })
}

/// Runs the desktop over `span` of its own clock, letting the io thread answer between steps.
fn run_clock(shell: &mut Shell, span: Duration) {
    let step = Duration::from_millis(50);
    for _ in 0..span.as_millis() / step.as_millis() {
        std::thread::sleep(Duration::from_millis(10));
        shell.cx.executor().advance_clock(step);
        shell.cx.run_until_parked();
    }
}

fn set_status(path: &Path, status: &str) {
    let content = std::fs::read_to_string(path).expect("read the plan");
    let next = content.replacen("status: active", &format!("status: {status}"), 1);
    std::fs::write(path, next).expect("write the plan");
}

#[test]
fn gpui_validate_flow() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let claude = goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_validate_flow", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Validate me"));
    let ws = text(&created, "/item/id");
    let branch = text(&created, "/item/branch");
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
    // Keeps the Plan panel up while the implement session has no tab.
    let reader = io
        .handle()
        .block_on(plan_session(&mut j, &client, &ws, &plan_path, "$READER"));
    // Turn 1 ticks every box, so the plan's tasks are done once it ends.
    control(&sandbox, "tick-plan", &format!("{plan_path}\n1\n"));
    control(&sandbox, "hold", "");
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::Implement,
            String::new(),
            vec![plan_path.clone()],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    let implement = session.id.clone();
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

    let steps_file = sandbox
        .root
        .join("desktop/config/native-validate-steps.json");
    std::fs::create_dir_all(steps_file.parent().expect("a config dir"))
        .expect("create the config dir");
    std::fs::write(&steps_file, STEPS_SEED).expect("seed the steps file");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    // A tab carrying the plan, as approving one seeds its stage tab; the plan itself opens as the
    // aside's Plan panel does, since a chip now opens the Library.
    let chip = format!("plan-chip:{plan_path}");
    shell.seed_doc_tab(&ws, &[(&plan_path, "plan")]);
    shell.wait(SETTLE, |d| painted(d, &chip));
    shell.show_plan(&ws, &implement);

    j.step("while the implement turn runs, the plan waits on the build");
    let (waiting, d) = shell.wait(START, |d| {
        let l = lifecycle(d);
        l["stage"] == "implement" && l["phase"] == "waiting"
    });
    let l = lifecycle(&d);
    j.guard(
        "the steps attach to the plan's implement session and show Implement, with no body",
        waiting
            && l["implement"] == implement.as_str()
            && l["badge"]["label"] == "Implement"
            && buttons(&d).is_empty(),
        json!({ "stage": l["stage"], "phase": l["phase"], "badge": l["badge"], "buttons": buttons(&d) }),
    );

    let row_dot = |d: &Value| d["shell"]["rowActivity"][ws.as_str()].clone();
    let (dotted, d) = shell.wait(SETTLE, |d| row_dot(d) == "working");
    j.guard(
        "the sidebar row's dot shows the turn running in it",
        dotted,
        json!({ "dot": row_dot(&d) }),
    );

    j.step("a read of the running implement session that keeps failing backs off");
    // Only a read without the session's tab goes to the server; the adopted tab detaches on close.
    let d = shell.dump();
    let own = tab_ids(&d, |t| t["key"] == implement.as_str());
    let detached = own
        .first()
        .is_none_or(|tab| shell.click(tab) && shell.chord("tab.close").1);
    FAILED_READS.store(0, Relaxed);
    FAIL_READS.store(true, Relaxed);
    let reading = shell.show_plan(&ws, &reader);
    run_clock(&mut shell, Duration::from_secs(15));
    FAIL_READS.store(false, Relaxed);
    let failed = FAILED_READS.load(Relaxed);
    eprintln!("failed session reads over 15 s: {failed}");
    // Back as it was: the steps after this read the implement tab.
    let spec = TabSpec {
        adopted: true,
        ..TabSpec::keyed(SESSION, &implement, "Implement")
    };
    let ws_id = ws.clone();
    let reopened = shell
        .nav(move |n, _, cx| n.open_tab(&ws_id, spec, cx))
        .is_some();
    shell.show_plan(&ws, &implement);
    // Two surfaces' flows each read it; a 1.5 s poll made 22 reads here.
    j.guard(
        "15 s of failures reads the session a few times, not every 1.5 s",
        detached && reading && reopened && (1..=10).contains(&failed),
        json!({ "tried": failed > 0, "backedOff": failed <= 10 }),
    );

    j.step("once the build ends, validation is offered");
    clear(&sandbox, "hold");
    control(&sandbox, "release", "");
    let (choosing, d) = shell.wait(START, |d| lifecycle(d)["phase"] == "choosing");
    let l = lifecycle(&d);
    j.guard(
        "the Validate stage offers a new agent, a subagent, Skip and Implement until validated",
        choosing
            && l["stage"] == "validate"
            && l["badge"]["label"] == "Validate"
            && l["badge"]["detail"].is_null()
            && buttons(&d)
                == [
                    "validate-agent",
                    "validate-inline",
                    "validate-skip",
                    "goal-implement-until-validated",
                ],
        json!({ "stage": l["stage"], "badge": l["badge"], "buttons": buttons(&d) }),
    );
    let (reviewed, d) = shell.wait(SETTLE, |d| row_dot(d) == "review");
    j.guard(
        "with the finished turn's tab open, the row's dot reads ready for review",
        reviewed,
        json!({ "dot": row_dot(&d) }),
    );

    j.step("Implement until validated, reached by Tab and pressed with Space, opens the goal sheet with a validation check");
    let pressed = press_by_keys(&mut shell, "goal-implement-until-validated");
    let (sheet, d) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let g = view(&d, "goal");
    let validation_row = g["checks"]
        .as_array()
        .is_some_and(|c| c.iter().any(|c| c["kind"] == "validation"));
    j.guard(
        "the sheet starts from the plan with Validation on, in the implement session",
        pressed
            && sheet
            && g["source"] == "plan"
            && g["withValidation"] == true
            && validation_row
            && g["runIn"]["mode"] == "this",
        json!({ "source": g["source"], "withValidation": g["withValidation"], "validationRow": validation_row, "runIn": g["runIn"]["mode"] }),
    );
    let closed = close_tab(&mut shell, "goal");

    j.step(
        "Run until met… from the board's card reuses the live implement session building the plan",
    );
    let scratch_ws = ws.clone();
    let other_pane = shell.nav(move |n, _, cx| {
        let tabs = n.tabs(&scratch_ws);
        tabs.split(Dir::Col, TabSpec::agent("Other pane"));
        cx.notify();
        tabs.focused
    });
    shell.click(&project_row);
    let card = format!("card:{ws}");
    let (board, _) = shell.wait(SETTLE, |d| page(d) == "board" && painted(d, &card));
    let menu =
        shell.right_click(&card) && shell.wait(SETTLE, |d| painted(d, "menu:run-until-met")).0;
    shell.click("menu:run-until-met");
    let (sheet, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(ws) && view(d, "goal")["ready"] == true
    });
    let target = tab_key(&d, "goal").map(|k| k["target"].clone());
    let panes = d["shell"]["tabs"]["panes"].as_array().into_iter().flatten();
    let pane_of = |kind: &str, key: Option<&str>| {
        panes.clone().find_map(|pane| {
            pane["tabs"]
                .as_array()?
                .iter()
                .any(|tab| tab["kind"] == kind && key.is_none_or(|key| tab["key"] == key))
                .then(|| pane["id"].as_u64())
                .flatten()
        })
    };
    let implement_pane = pane_of("session", Some(&implement));
    let reused_pane = implement_pane.is_some()
        && implement_pane != Some(u64::from(other_pane))
        && pane_of("goal", None) == implement_pane;
    let run_in = view(&d, "goal")["runIn"]["mode"].clone();
    let reclosed = close_tab(&mut shell, "goal");
    let scratch_ws = ws.clone();
    shell.nav(move |n, _, cx| {
        n.tabs(&scratch_ws).close_pane(other_pane);
        cx.notify();
    });
    j.guard(
        "the sheet targets that session, not a new one",
        closed
            && board
            && menu
            && sheet
            && target == Some(json!({ "kind": "session", "id": implement }))
            && run_in == "this"
            && reused_pane
            && reclosed,
        json!({ "target": target, "runIn": run_in, "reusedPane": reused_pane }),
    );

    j.step("a Validate in new agent the server refuses says so, and validation is still offered");
    FAIL_VALIDATE_STARTS.store(1, Relaxed);
    let pressed = press(&mut shell, "validate-agent");
    let (toasted, d) = shell.wait(SETTLE, |d| {
        toast(d)["message"] == "Validation didn't start" && lifecycle(d)["busy"].is_null()
    });
    let refused = validations(&io, &client, &ws, &implement);
    j.guard(
        "the toast reads Validation didn't start, no validate session starts, and the choice stays",
        pressed
            && toasted
            && refused.is_empty()
            && lifecycle(&d)["phase"] == "choosing"
            && has(&d, "validate-agent")
            && recorded(&steps_file, &implement).is_none(),
        json!({
            "toast": toast(&d)["message"],
            "validations": refused.len(),
            "phase": lifecycle(&d)["phase"],
            "step": recorded(&steps_file, &implement),
        }),
    );
    FAIL_VALIDATE_STARTS.store(0, Relaxed);

    j.step("Validate in new agent starts a linked validate session");
    // A validate session reads its controls from `goal-control/validate/`.
    control_for(&sandbox, "validate", "hold", "");
    control(&sandbox, "hold-summary", "");
    control(&sandbox, "validation-report", REPORT_ISSUES);
    // The start's reply is held until the Plan panel that asked has left the screen.
    shell.link().stalled.store(true, Relaxed);
    let pressed = press(&mut shell, "validate-agent");
    let (starting, _) = shell.wait(SETTLE, |d| lifecycle(d)["busy"] == "agent");
    let left = drop_plan_panel(&mut shell);
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(START, |d| {
        let tab = tabs(d)
            .iter()
            .any(|t| t["kind"] == "session" && t["title"] == "Validate");
        tab && recorded(&steps_file, &implement).as_deref() == Some("agent")
    });
    j.guard(
        "a start whose Plan panel left the screen mid-flight still opens the validate tab and records the step",
        pressed && starting && left && landed,
        json!({ "starting": starting, "landed": landed, "step": recorded(&steps_file, &implement) }),
    );
    shell.show_plan(&ws, &implement);
    let (validating, d) = shell.wait(START, |d| {
        let l = lifecycle(d);
        l["phase"] == "validating" && l["step"]["kind"] == "agent" && has(d, "validate-open")
    });
    let first = validations(&io, &client, &ws, &implement);
    let validate = first.first().cloned().unwrap_or_default();
    j.alias(&validate, "$VALIDATE_1");
    let l = lifecycle(&d);
    let opened = tabs(&d)
        .iter()
        .any(|t| t["kind"] == "session" && t["key"] == validate.as_str());
    j.guard(
        "one validate session links to the implement session, its tab opens, and the steps say it runs in a new agent",
        closed
            && validating
            && first.len() == 1
            && l["step"]["sessionId"] == validate.as_str()
            && l["badge"]["detail"] == "Running in a new agent"
            && has(&d, "validate-open")
            && opened,
        json!({
            "validations": first.len(),
            "badge": l["badge"],
            "buttons": buttons(&d),
            "tabOpened": opened,
        }),
    );
    // Waits through the shell, which runs the desktop; a bare sleep would stall it.
    shell.wait(START, |_| !user_lines(&sandbox, &validate).is_empty());
    let asked = user_lines(&sandbox, &validate)
        .into_iter()
        .next()
        .unwrap_or_default();
    j.guard(
        "its first turn asks /validate_plan for this plan",
        asked.contains("/validate_plan") && asked.contains(&plan_path),
        json!({ "validatePlan": asked.contains("/validate_plan"), "namesPlan": asked.contains(&plan_path) }),
    );

    j.step("while the summary is out, the step holds on Summarizing");
    clear(&sandbox, "validate/hold");
    control(&sandbox, "release", "");
    let held_file = sandbox.root.join("goal-control/summary-held");
    let (held, _) = shell.wait(START, |_| held_file.is_file());
    let (summarizing, d) = shell.wait(SETTLE, |d| lifecycle(d)["phase"] == "summarizing");
    j.guard(
        "the report is read, and the badge says Summarizing until the summary lands",
        held && summarizing
            && lifecycle(&d)["badge"]["detail"] == "Summarizing"
            && lifecycle(&d)["report"].is_null(),
        json!({ "held": held, "badge": lifecycle(&d)["badge"], "report": lifecycle(&d)["report"] }),
    );

    j.step("the summary's issues block, with the first four checks shown");
    control(&sandbox, "validation-summary", SUMMARY_ISSUES);
    clear(&sandbox, "hold-summary");
    control(&sandbox, "release", "");
    let (issues, d) = shell.wait(SETTLE, |d| lifecycle(d)["phase"] == "issues");
    let l = lifecycle(&d);
    let r = &l["report"];
    j.guard(
        "two summarized issues, four of six checks and a more line, a note, a manual check",
        issues
            && r["judged"] == true
            && r["gate"] == "2 issues block the merge"
            && r["checks"].as_array().map(Vec::len) == Some(4)
            && r["shown"] == 4
            && r["more"] == "2 more checks"
            && l["findings"] == json!([ISSUE_A, ISSUE_B])
            && r["notes"] == json!(["The theme file was already large"])
            && r["manual"] == json!(["The theme looks right"])
            && l["badge"]["detail"] == "2 issues",
        json!({ "badge": l["badge"], "findings": l["findings"], "report": r }),
    );
    let fix_rows = buttons(&d)
        .into_iter()
        .filter(|b| b.starts_with("validation-fix:"))
        .collect::<Vec<_>>();
    j.guard(
        "Full report, Accept, Fix until met and Fix all, a fix per issue and none per passed check",
        [
            "validation-full-report",
            "validation-accept",
            "goal-fix-until-met",
            "validation-fix-all",
        ]
        .iter()
        .all(|b| has(&d, b))
            && fix_rows == ["validation-fix:issue:0", "validation-fix:issue:1"],
        json!({ "buttons": buttons(&d) }),
    );

    j.step("the steps file keeps what it could read of another build's entries");
    let raw: Value = std::fs::read(&steps_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // The summary write is this client's own host, beside the seeded one.
    let wrote = (raw["hosts"].as_object()).is_some_and(|h| h.keys().any(|k| k != "elsewhere"));
    let kept = &raw["hosts"]["elsewhere"]["byImplement"]["kept"]["kind"];
    j.guard(
        "after this client's writes, the entry it could read is still there",
        wrote && kept == "skipped",
        json!({ "wrote": wrote, "kept": kept }),
    );

    j.step("Fix until met opens the goal sheet on the findings");
    let pressed = press(&mut shell, "goal-fix-until-met");
    let (sheet, d) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let g = view(&d, "goal");
    j.guard(
        "the sheet starts from the validation, carrying both findings, in the implement session",
        pressed
            && sheet
            && g["source"] == "validation"
            && g["findings"] == json!([ISSUE_A, ISSUE_B])
            && g["runIn"]["mode"] == "this",
        json!({ "source": g["source"], "findings": g["findings"], "runIn": g["runIn"]["mode"] }),
    );
    let closed = close_tab(&mut shell, "goal");

    j.step("Fix with agent sends one finding to the implement chat");
    let before = user_lines(&sandbox, &implement).len();
    // The send waits on the implement tab's first read, held until the Plan panel has left the screen.
    shell.link().stalled.store(true, Relaxed);
    let pressed = press(&mut shell, "validation-fix:issue:1");
    let (sending, _) = shell.wait(SETTLE, |d| lifecycle(d)["busy"] == "fix");
    let left = drop_plan_panel(&mut shell);
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(START, |_| {
        user_lines(&sandbox, &implement).len() > before
            && recorded(&steps_file, &implement).as_deref() == Some("fixing")
    });
    j.guard(
        "a send whose Plan panel left the screen mid-flight still reaches the chat and records the fix",
        pressed && sending && left && landed,
        json!({ "sending": sending, "landed": landed, "step": recorded(&steps_file, &implement) }),
    );
    shell.show_plan(&ws, &implement);
    let sent = user_lines(&sandbox, &implement)
        .get(before)
        .cloned()
        .unwrap_or_default();
    j.guard(
        "the implement session's next turn is the fix prompt with only the second finding",
        closed
            && sent.starts_with(FIX_ALL)
            && sent.contains(&format!("- {ISSUE_B}"))
            && !sent.contains(ISSUE_A),
        json!({
            "fixPrompt": sent.starts_with(FIX_ALL),
            "second": sent.contains(&format!("- {ISSUE_B}")),
            "first": sent.contains(ISSUE_A),
        }),
    );
    let (fixing, d) = shell.wait(SETTLE, |d| lifecycle(d)["step"]["kind"] == "fixing");
    let step = lifecycle(&d)["step"].clone();
    let (offered, d) = shell.wait(START, |d| {
        lifecycle(d)["phase"] == "choosing" && !working(&io, &client, &ws, &implement)
    });
    j.guard(
        "the step turns to fixing, and once that turn ends validation is offered again",
        fixing && offered && has(&d, "validate-agent"),
        json!({ "step": step, "phase": lifecycle(&d)["phase"] }),
    );

    j.step("a failed summary falls back to the report's own parse");
    clear(&sandbox, "validation-summary");
    control(&sandbox, "validation-report", REPORT_FALLBACK);
    let pressed = press(&mut shell, "validate-agent");
    let (parsed, d) = shell.wait(START, |d| {
        let l = lifecycle(d);
        l["phase"] == "issues" && l["report"]["judged"] == false
    });
    let l = lifecycle(&d);
    let r = &l["report"];
    let failed = r["checks"]
        .as_array()
        .and_then(|c| c.iter().position(|c| c["outcome"] == "fail"));
    let check_fix = failed.map(|i| format!("validation-fix:check:{i}"));
    j.guard(
        "the parse's issue and its failed check become the findings, with a fix on the failed check",
        pressed
            && parsed
            && l["findings"] == json!([ISSUE_A, "Failed check: widget tests"])
            && failed.is_some_and(|i| r["checks"][i]["fix"] == true)
            && check_fix.as_deref().is_some_and(|id| has(&d, id))
            && validations(&io, &client, &ws, &implement).len() == 2,
        json!({ "findings": l["findings"], "checks": r["checks"], "buttons": buttons(&d) }),
    );

    j.step("a fix the ended implement chat can't take leaves the step alone");
    let _ = io.handle().block_on(client.kill_session(implement.clone()));
    let ended = |io: &Io| {
        io.handle()
            .block_on(client.list_sessions(ws.clone()))
            .unwrap_or_default()
            .iter()
            .any(|s| s.id == implement && is_terminal(s.state))
    };
    let deadline = std::time::Instant::now() + SETTLE;
    while !ended(&io) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let parked = claude.with_extension("off");
    std::fs::rename(&claude, &parked).expect("take the harness away");
    let before = user_lines(&sandbox, &implement).len();
    let refused = press(&mut shell, "validation-fix-all");
    let (failed, d) = shell.wait(SETTLE, |d| {
        lifecycle(d)["busy"].is_null() && toast(d)["message"] == "Fix didn't start"
    });
    let l = lifecycle(&d);
    std::fs::rename(&parked, &claude).expect("bring the harness back");
    j.guard(
        "the send is dropped: the step stays on its issues, and a toast, not the plan, says the chat couldn't be resumed",
        ended(&io)
            && refused
            && failed
            && l["phase"] == "issues"
            && l["step"]["kind"] != "fixing"
            && toast(&d)["body"] == DROPPED
            && l["error"].is_null()
            && user_lines(&sandbox, &implement).len() == before,
        json!({
            "phase": l["phase"],
            "step": l["step"]["kind"],
            "toast": [toast(&d)["message"], toast(&d)["body"]],
            "inline": l["error"],
        }),
    );

    j.step("Fix all sends every finding, and validation is offered again");
    let before = user_lines(&sandbox, &implement).len();
    let fixed = press(&mut shell, "validation-fix-all");
    shell.wait(START, |_| user_lines(&sandbox, &implement).len() > before);
    let sent = user_lines(&sandbox, &implement)
        .get(before)
        .cloned()
        .unwrap_or_default();
    let (offered, _) = shell.wait(START, |d| {
        lifecycle(d)["phase"] == "choosing" && !working(&io, &client, &ws, &implement)
    });
    j.guard(
        "the fix prompt carries the issue and the failed check, then the choice returns",
        fixed
            && sent.starts_with(FIX_ALL)
            && sent.contains(&format!("- {ISSUE_A}"))
            && sent.contains("- Failed check: widget tests")
            && offered,
        json!({
            "fixPrompt": sent.starts_with(FIX_ALL),
            "issue": sent.contains(&format!("- {ISSUE_A}")),
            "failedCheck": sent.contains("- Failed check: widget tests"),
            "offered": offered,
        }),
    );

    j.step("a clean validation settles, and the plan's promotion reads as passed");
    control(&sandbox, "validation-report", REPORT_CLEAN);
    control(&sandbox, "validation-summary", SUMMARY_CLEAN);
    let pressed = press(&mut shell, "validate-agent");
    let (settled, d) = shell.wait(START, |d| {
        let l = lifecycle(d);
        l["stage"] == "review" && l["validationLine"].is_string()
    });
    let unpromoted = lifecycle(&d)["validationLine"].clone();
    set_status(&plan, "implemented");
    let (passed, d) = shell.wait(SETTLE, |d| {
        lifecycle(d)["validationLine"] == "Validation passed"
    });
    let l = lifecycle(&d);
    j.guard(
        "the Review stage says the plan wasn't promoted, then Validation passed once it is",
        pressed
            && settled
            && unpromoted == "Validation finished, plan not promoted"
            && passed
            && l["stage"] == "review"
            && l["badge"]["label"] == "Review"
            && has(&d, "validation-report")
            && has(&d, "review-changes"),
        json!({ "before": unpromoted, "line": l["validationLine"], "badge": l["badge"], "buttons": buttons(&d) }),
    );

    j.step("Resend on the plan's checklist delivers a change request no surface delivered");
    const ASK: &str = "Rename the theme flag.";
    io.handle()
        .block_on(j.call(
            &client,
            Request::SubmitReview {
                req: SubmitReviewRequest {
                    workstream_id: ws.clone(),
                    verdict: ReviewVerdict::RequestChanges,
                    summary: Some(ASK.into()),
                },
            },
        ))
        .expect("submit_review");
    let round = || {
        io.handle()
            .block_on(client.get_review(ws.clone()))
            .ok()
            .and_then(|r| r.rounds.last().cloned())
    };
    let before = user_lines(&sandbox, &implement).len();
    let focused = focus_plan(&mut shell);
    let (offered, _) = shell.wait(SETTLE, |d| has(d, "review-resend"));
    let resent = press(&mut shell, "review-resend");
    let deadline = std::time::Instant::now() + START;
    while !round().is_some_and(|r| r.delivered) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let (gone, d) = shell.wait(SETTLE, |d| !has(d, "review-resend"));
    let copies = user_lines(&sandbox, &implement)[before..]
        .iter()
        .filter(|t| t.contains(ASK))
        .count();
    j.guard(
        "the round is marked delivered, the implement chat takes it once, and Resend leaves the checklist",
        focused && offered && resent && round().is_some_and(|r| r.delivered) && copies == 1 && gone,
        json!({
            "offered": offered,
            "delivered": round().map(|r| r.delivered),
            "copies": copies,
            "buttons": buttons(&d),
        }),
    );

    j.step("an approved review moves the plan to Ship, whose Ship shows busy while a ship starts");
    io.handle()
        .block_on(j.call(
            &client,
            Request::SubmitReview {
                req: SubmitReviewRequest {
                    workstream_id: ws.clone(),
                    verdict: ReviewVerdict::Approve,
                    summary: None,
                },
            },
        ))
        .expect("submit_review");
    let focused = focus_plan(&mut shell);
    let (offered, _) = shell.wait(SETTLE, |d| {
        lifecycle(d)["stage"] == "ship"
            && lifecycle(d)["canShip"] == true
            && painted(d, "lifecycle-ship")
    });
    let checked =
        shell.click("lifecycle-ship") && shell.wait(SETTLE, |d| painted(d, "ship-check-ship")).0;
    shell.link().stalled.store(true, Relaxed);
    let shipped = shell.click("ship-check-ship");
    let (busy, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == true && painted(d, "lifecycle-ship:spinner")
    });
    shell.link().stalled.store(false, Relaxed);
    let (done, _) = shell.wait(START, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == false
    });
    j.guard(
        "Ship draws its spinner until the Ship session has started",
        focused && offered && checked && shipped && busy && done,
        json!({ "ship": d["shell"]["changes"]["ship"], "buttons": buttons(&d) }),
    );

    j.step("an open PR moves the plan to Ship, and a merged one to Shipped");
    // The Ship session took the focus, and the Plan panel follows the focused session.
    shell.show_plan(&ws, &implement);
    let pr = |state: &'static str| FakePr {
        title: Some("Theme the app"),
        head: Some("e2e/theme"),
        ..FakePr::new(7, state)
    };
    set_pr(&gh_state, "7", &pr("OPEN"));
    set_pr(&gh_state, &branch, &pr("OPEN"));
    io.handle()
        .block_on(j.call(
            &client,
            Request::AttachWorkstreamPr {
                id: ws.clone(),
                pr_number: 7,
            },
        ))
        .expect("attach_workstream_pr");
    // The approval already moved the stage to Ship; wait on the PR itself.
    let (ship, d) = shell.wait(SETTLE, |d| {
        lifecycle(d)["stage"] == "ship" && lifecycle(d)["badge"]["detail"] == "PR #7 open"
    });
    let l = lifecycle(&d);
    let rows = l["rows"].clone();
    j.guard(
        "Ship: PR #7 open, with Open PR",
        ship && l["badge"]["detail"] == "PR #7 open"
            && rows.as_array().is_some_and(|r| {
                r.iter()
                    .any(|r| r["label"] == "PR #7 open" && r["done"] == false)
            })
            && has(&d, "lifecycle-open-pr"),
        json!({ "badge": l["badge"], "rows": rows, "buttons": buttons(&d) }),
    );
    set_pr(&gh_state, "7", &pr("MERGED"));
    set_pr(&gh_state, &branch, &pr("MERGED"));
    io.handle()
        .block_on(j.call(
            &client,
            Request::AttachWorkstreamPr {
                id: ws.clone(),
                pr_number: 7,
            },
        ))
        .expect("attach_workstream_pr");
    let (shipped, d) = shell.wait(SETTLE, |d| lifecycle(d)["stage"] == "shipped");
    let l = lifecycle(&d);
    j.guard(
        "Shipped: PR #7 merged, checked",
        shipped
            && l["badge"]["label"] == "Shipped"
            && l["badge"]["detail"] == "PR #7 merged"
            && l["rows"].as_array().is_some_and(|r| {
                r.iter()
                    .any(|r| r["label"] == "PR #7 merged" && r["done"] == true)
            }),
        json!({ "badge": l["badge"], "rows": l["rows"] }),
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
