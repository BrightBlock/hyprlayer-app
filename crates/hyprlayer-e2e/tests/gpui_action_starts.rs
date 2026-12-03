//! How the app actions start through the GPUI shell, against `goal_stub`'s claude: the met goal's
//! Validate plan when the server refuses the start. Needs `--features gpui`.
#![cfg(unix)] // windows: the goal's checks are POSIX shell

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{Goal, GoalDetail, GoalSpec, GoalStatus};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::review::flow::FAIL_VALIDATE_STARTS;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control};
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const GOAL_WAIT: Duration = Duration::from_secs(120);

const PLAN: &str = "---\ntitle: Counter plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Counter plan\n\n## Phase 1: Count\n\n### Changes Required\n\n- [ ] Raise the counter\n\n\
### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists: `test -f counter.txt`\n";

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .collect()
}

fn session<'a>(dump: &'a Value, id: &str) -> &'a Value {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == "session" && t["key"] == id)
        .map_or(&Value::Null, |t| &t["view"])
}

fn handoff<'a>(dump: &'a Value, id: &str) -> &'a Value {
    &session(dump, id)["goalCard"]["handoff"]
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["toast"]
}

async fn derive(j: &mut Journey, client: &RpcClient, ws: &str, plan_path: &str) -> GoalSpec {
    let request = json!({
        "workstreamId": ws, "source": "plan", "harness": null, "text": null, "planPath": plan_path,
        "phases": [], "researchPath": null, "findings": [],
    });
    let request: Request = serde_json::from_value(json!({ "derive_goal": { "request": request } }))
        .expect("derive_goal is a command");
    let spec = j.call(client, request).await.expect("derive_goal");
    serde_json::from_value(spec).expect("derive_goal answers a spec")
}

async fn start(j: &mut Journey, client: &RpcClient, ws: &str, plan: &str, spec: GoalSpec) -> Goal {
    let target = GoalTarget::NewSession {
        workstream_id: ws.into(),
        stage: Stage::Implement,
        harness: Some(Harness::Claude),
        model: None,
        effort: None,
        permission_mode: None,
        attached_docs: vec![plan.to_string()],
    };
    let request = Request::StartGoal {
        request: StartGoalRequest { target, spec },
    };
    let started = j.call(client, request).await.expect("start_goal");
    let goal: Goal = serde_json::from_value(started).expect("start_goal answers a goal");
    j.alias(&goal.id, "$GOAL");
    j.alias(&goal.session_id, "$GOAL_SESSION");
    goal
}

fn wait_met(io: &Io, client: &RpcClient, goal: &str) -> Option<GoalDetail> {
    let deadline = Instant::now() + GOAL_WAIT;
    loop {
        let detail = io.handle().block_on(client.get_goal(goal.to_string())).ok();
        let done = detail
            .as_ref()
            .is_some_and(|d| d.goal.status != GoalStatus::Running);
        if done || Instant::now() >= deadline {
            return detail;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Opens or focuses a session's tab from the status bar's sessions popover.
fn open_session(shell: &mut Shell, id: &str) -> bool {
    let row = format!("sessions:{id}");
    if !painted(&shell.dump(), "sessions-popover") {
        shell.click("status-sessions");
    }
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

fn validations(io: &Io, client: &RpcClient, ws: &str) -> Vec<String> {
    (io.handle().block_on(client.list_sessions(ws.to_string())))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.stage == Stage::Validate)
        .map(|s| s.id)
        .collect()
}

#[test]
fn gpui_action_starts() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_action_starts", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Actions"));
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan = shared.join("plans").join("counter.md");
    std::fs::create_dir_all(plan.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&plan, PLAN).expect("write the plan");
    let plan = plan.display().to_string();
    // Turn 1 ticks the plan's boxes, so its box checks pass.
    control(&sandbox, "tick-plan", &format!("{plan}\n1\n"));
    let spec = io.handle().block_on(derive(&mut j, &client, &ws, &plan));
    let goal = io
        .handle()
        .block_on(start(&mut j, &client, &ws, &plan, spec));
    let met = wait_met(&io, &client, &goal.id);

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("the hand-off's Validate plan the server refuses says so, and offers it again");
    let opened = open_session(&mut shell, &goal.session_id);
    let (offered, _) = shell.wait(SETTLE, |d| {
        painted(d, "goal-handoff-validate") && handoff(d, &goal.session_id).is_object()
    });
    FAIL_VALIDATE_STARTS.store(1, Relaxed);
    let pressed = shell.click("goal-handoff-validate");
    let (toasted, d) = shell.wait(SETTLE, |d| {
        toast(d)["message"] == "Validation didn't start"
            && handoff(d, &goal.session_id)["validating"] == false
    });
    let started = validations(&io, &client, &ws);
    j.guard(
        "the toast reads Validation didn't start, no validate session starts, and Validate plan stays enabled",
        met.as_ref().is_some_and(|m| m.goal.status == GoalStatus::Met)
            && opened
            && offered
            && pressed
            && toasted
            && started.is_empty()
            && handoff(&d, &goal.session_id)["enabled"]
                .as_array()
                .is_some_and(|b| b.iter().any(|b| b == "goal-handoff-validate")),
        json!({
            "toast": toast(&d)["message"],
            "validations": started.len(),
            "handoff": handoff(&d, &goal.session_id),
        }),
    );
    FAIL_VALIDATE_STARTS.store(0, Relaxed);

    shell.quit();
    drop(server);
    j.finish();
}
