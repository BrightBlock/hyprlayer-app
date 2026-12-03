//! The met goal card's hand-off (`GoalHandoff`) in a GPUI session tab, against `goal_stub`'s
//! claude: Validate plan, Review changes and Ship after a plan goal is met, the validation it
//! starts, no Validate plan once the goal carried a Validation check, and Ship and Review changes
//! reaching G10's Ship check and the review workspace. Needs `--features gpui`.
#![cfg(unix)] // windows: the goal's checks are POSIX shell

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{
    Goal, GoalCheck, GoalDetail, GoalLimits, GoalPauseReason, GoalSource, GoalSpec, GoalStatus,
    GoalStep,
};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{notified, notified_since, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control};
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const GOAL_WAIT: Duration = Duration::from_secs(120);

const PLAN: &str = "---\ntitle: Counter plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Counter plan\n\n## Phase 1: Count\n\n### Changes Required\n\n- [ ] Raise the counter\n\n\
### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists: `test -f counter.txt`\n";

const REPORT_CLEAN: &str = "## Validation Report: Counter plan\n\n\
### Automated Verification Results\n- Passed: test -f counter.txt\n\n\
### Potential Issues\n- None\n";
const SUMMARY_CLEAN: &str = r#"{"gate":"PASS","checks":[{"text":"test -f counter.txt","outcome":"pass"}],"issues":[],"notes":[],"manual":[]}"#;

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .collect()
}

/// The open session tab on `id`'s view.
fn session<'a>(dump: &'a Value, id: &str) -> &'a Value {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == "session" && t["key"] == id)
        .map_or(&Value::Null, |t| &t["view"])
}

fn card<'a>(dump: &'a Value, id: &str) -> &'a Value {
    &session(dump, id)["goalCard"]
}

fn handoff_buttons(dump: &Value, id: &str) -> Vec<String> {
    handoff_list(dump, id, "buttons")
}

fn handoff_list(dump: &Value, id: &str, key: &str) -> Vec<String> {
    card(dump, id)["handoff"][key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_string))
        .collect()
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

async fn start(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    plan_path: &str,
    spec: GoalSpec,
    alias: &str,
) -> Goal {
    let started = j
        .call(
            client,
            Request::StartGoal {
                request: StartGoalRequest {
                    target: GoalTarget::NewSession {
                        workstream_id: ws.into(),
                        stage: Stage::Implement,
                        harness: Some(Harness::Claude),
                        model: None,
                        effort: None,
                        permission_mode: None,
                        attached_docs: vec![plan_path.to_string()],
                    },
                    spec,
                },
            },
        )
        .await
        .expect("start_goal");
    let goal: Goal = serde_json::from_value(started).expect("start_goal answers a goal");
    j.alias(&goal.id, format!("${alias}_GOAL"));
    j.alias(&goal.session_id, format!("${alias}_SESSION"));
    goal
}

/// An implement session started over RPC, with no tab, on `input`.
async fn implement(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    input: &str,
    alias: &str,
) -> String {
    let (session, _, stream, events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::Implement,
            input.to_string(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, format!("${alias}_SESSION"));
    j.call(
        client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let _ = client.cancel_stream(stream).await;
    drop(events);
    session.id
}

fn wait_met(io: &Io, client: &RpcClient, goal: &str) -> Option<GoalDetail> {
    wait_goal(io, client, goal, |g| g.status != GoalStatus::Running)
}

fn wait_goal(
    io: &Io,
    client: &RpcClient,
    goal: &str,
    done: impl Fn(&Goal) -> bool,
) -> Option<GoalDetail> {
    let deadline = Instant::now() + GOAL_WAIT;
    loop {
        let detail = io.handle().block_on(client.get_goal(goal.to_string())).ok();
        if detail.as_ref().is_some_and(|d| done(&d.goal)) || Instant::now() >= deadline {
            return detail;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A goal on a fresh general session, closed by one command check.
async fn start_checked(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    command: &str,
    alias: &str,
) -> Goal {
    let spec = GoalSpec {
        condition: format!("E2E_{alias}"),
        work_prompt: "Work toward the goal.".into(),
        source: GoalSource::Composer,
        source_ref: None,
        source_phase: None,
        checks: vec![GoalCheck::Command {
            command: command.into(),
            timeout_secs: 2,
            label: None,
            cwd: None,
            phases: vec![],
        }],
        limits: GoalLimits {
            max_iterations: 5,
            max_cost_usd: Some(10.0),
            max_tokens: None,
            max_active_secs: 3600,
        },
    };
    let started = j
        .call(
            client,
            Request::StartGoal {
                request: StartGoalRequest {
                    target: GoalTarget::NewSession {
                        workstream_id: ws.into(),
                        stage: Stage::General,
                        harness: Some(Harness::Claude),
                        model: None,
                        effort: None,
                        permission_mode: None,
                        attached_docs: vec![],
                    },
                    spec,
                },
            },
        )
        .await
        .expect("start_goal");
    let goal: Goal = serde_json::from_value(started).expect("start_goal answers a goal");
    j.alias(&goal.id, format!("${alias}_GOAL"));
    j.alias(&goal.session_id, format!("${alias}_SESSION"));
    goal
}

fn titles(posted: &[(String, String)]) -> Vec<&str> {
    posted.iter().map(|(t, _)| t.as_str()).collect()
}

/// Opens or focuses a session's tab from the status bar's sessions popover.
fn open_session(shell: &mut Shell, id: &str) -> bool {
    let row = format!("sessions:{id}");
    if !painted(&shell.dump(), "sessions-popover") {
        shell.click("status-sessions");
    }
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

fn write_plan(dir: &std::path::Path, name: &str) -> String {
    let path = dir.join("plans").join(name);
    std::fs::create_dir_all(path.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&path, PLAN).expect("write the plan");
    path.display().to_string()
}

#[test]
fn gpui_goal_handoff() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let claude = goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_goal_handoff", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Hand off"));
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));
    // The ready card needs changes to review.
    std::fs::write(worktree.join("work.txt"), "work\n").expect("write a change");
    let plan_a = write_plan(&shared, "counter-a.md");
    let plan_b = write_plan(&shared, "counter-b.md");
    control(&sandbox, "validation-report", REPORT_CLEAN);
    control(&sandbox, "validation-summary", SUMMARY_CLEAN);

    // Turn 1 ticks the plan's boxes, so its box checks pass.
    control(&sandbox, "tick-plan", &format!("{plan_a}\n1\n"));
    let derived = io.handle().block_on(derive(&mut j, &client, &ws, &plan_a));
    let plain = io
        .handle()
        .block_on(start(&mut j, &client, &ws, &plan_a, derived, "PLAIN"));
    let met = wait_met(&io, &client, &plain.id);

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("a met plan goal's card hands off to validation, review and ship");
    let opened = open_session(&mut shell, &plain.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &plain.session_id)["status"] == "met"
            && card(d, &plain.session_id)["handoff"].is_object()
    });
    let c = card(&d, &plain.session_id);
    j.guard(
        "the goal is met, and its card says so with the condition and Validate plan, Review changes and Ship",
        met.as_ref().is_some_and(|m| m.goal.status == GoalStatus::Met)
            && opened
            && shown
            && c["title"] == "Goal met"
            && met
                .as_ref()
                .is_some_and(|m| c["condition"] == m.goal.condition.as_str())
            && handoff_buttons(&d, &plain.session_id)
                == ["goal-handoff-validate", "goal-handoff-review", "goal-handoff-ship"],
        json!({
            "status": met.as_ref().map(|m| m.goal.status.as_str()),
            "title": c["title"],
            "body": c["body"].as_str().is_some_and(|b| b.starts_with("1 iteration · ") && b.ends_with("last check: 2 of 2 passed")),
            "buttons": handoff_buttons(&d, &plain.session_id),
        }),
    );

    let (held, d) = shell.wait(SETTLE, |d| {
        let s = session(d, &plain.session_id);
        s["readyPhase"] == "choosing" && s["readyHeld"] == true
    });
    let s = session(&d, &plain.session_id);
    j.guard(
        "the ready card steps aside while the met goal offers the next step",
        held && s["ready"].is_null(),
        json!({ "phase": s["readyPhase"], "held": s["readyHeld"], "ready": s["ready"].is_object() }),
    );

    j.step("the goal's iteration divider counts it against the limit, and its checks close it");
    let max = met.as_ref().map_or(0, |m| m.goal.limits.max_iterations);
    let rows = |d: &Value| -> Vec<Value> {
        session(d, &plain.session_id)["rows"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let (labelled, d) = shell.wait(SETTLE, |d| {
        rows(d).iter().any(|r| {
            r["kind"] == "goalIteration"
                && r["label"]
                    .as_str()
                    .is_some_and(|l| l.starts_with("Iteration 1 of "))
        })
    });
    let label = rows(&d)
        .into_iter()
        .find(|r| r["kind"] == "goalIteration")
        .map(|r| r["label"].clone())
        .unwrap_or_default();
    let parts: Vec<&str> = label.as_str().unwrap_or_default().split(" · ").collect();
    let checks = session(&d, &plain.session_id)["goalChecks"].clone();
    j.guard(
        "the divider reads Iteration 1 of the goal's limit with its time and spend, and a strip closes it with its checks",
        labelled
            && parts.first() == Some(&format!("Iteration 1 of {max}").as_str())
            && parts.len() == 3
            && checks == json!([{ "n": 1, "summary": "All 2 passed", "failed": false }])
            && painted(&d, "goal-check-strip:1"),
        json!({ "first": parts.first(), "parts": parts.len(), "checks": checks }),
    );

    j.step("Validate plan starts a validate session linked to the goal's session, even one whose harness won't launch");
    // The launch fails after the start, so the session's own tab says so, as Tauri's does.
    let parked = claude.with_extension("off");
    std::fs::rename(&claude, &parked).expect("take the harness away");
    shell.click("goal-handoff-validate");
    let linked = |io: &Io| {
        io.handle()
            .block_on(client.list_sessions(ws.clone()))
            .unwrap_or_default()
            .into_iter()
            .filter(|s| {
                s.stage == Stage::Validate
                    && s.parent_session_id.as_deref() == Some(plain.session_id.as_str())
            })
            .map(|s| s.id)
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + SETTLE;
    let found = loop {
        let found = linked(&io);
        if !found.is_empty() || Instant::now() >= deadline {
            break found;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if let Some(id) = found.first() {
        j.alias(id, "$HANDOFF_VALIDATE");
    }
    let (gone, d) = shell.wait(SETTLE, |d| {
        card(d, &plain.session_id)["handoff"].is_null()
            && tabs(d).iter().any(|t| {
                t["kind"] == "session" && found.first().is_some_and(|id| t["key"] == id.as_str())
            })
    });
    std::fs::rename(&parked, &claude).expect("bring the harness back");
    j.guard(
        "one linked validate session, its tab opens with no toast, and the hand-off leaves the card",
        found.len() == 1 && gone && d["shell"]["toast"].is_null(),
        json!({
            "validations": found.len(),
            "handoff": card(&d, &plain.session_id)["handoff"],
            "toast": d["shell"]["toast"]["message"],
        }),
    );
    let back = open_session(&mut shell, &plain.session_id);
    let (returned, d) = shell.wait(SETTLE, |d| {
        let s = session(d, &plain.session_id);
        s["readyHeld"] == false && s["ready"].is_object()
    });
    let s = session(&d, &plain.session_id);
    j.guard(
        "once a validate step exists the goal no longer owns the next step, and the ready card returns",
        back && returned,
        json!({ "held": s["readyHeld"], "ready": s["ready"].is_object() }),
    );

    j.step("a goal that carried a Validation check offers no Validate plan");
    control(&sandbox, "tick-plan", &format!("{plan_b}\n1\n"));
    let mut spec = io.handle().block_on(derive(&mut j, &client, &ws, &plan_b));
    spec.checks.push(GoalCheck::Validation {
        plan_path: plan_b.clone(),
    });
    let from = notified(&shell.dump()).len();
    let validated = io
        .handle()
        .block_on(start(&mut j, &client, &ws, &plan_b, spec, "VALIDATED"));
    let met = wait_met(&io, &client, &validated.id);
    let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
    let posted = notified_since(&d, from);
    j.guard(
        "met out of view, it posts Goal met under the workstream's title once",
        told && titles(&posted) == ["Hand off: Goal met"],
        json!({ "posted": titles(&posted) }),
    );
    let opened = open_session(&mut shell, &validated.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &validated.session_id)["handoff"].is_object()
    });
    j.guard(
        "the card offers Review changes and Ship only",
        met.as_ref()
            .is_some_and(|m| m.goal.status == GoalStatus::Met)
            && opened
            && shown
            && handoff_buttons(&d, &validated.session_id)
                == ["goal-handoff-review", "goal-handoff-ship"],
        json!({
            "status": met.as_ref().map(|m| m.goal.status.as_str()),
            "buttons": handoff_buttons(&d, &validated.session_id),
        }),
    );

    j.step("Ship opens G10's Ship check and Review changes opens the review");
    std::fs::write(worktree.join("README.md"), "# demo\n\nShipped.\n").expect("edit the readme");
    let both = ["goal-handoff-review", "goal-handoff-ship"];
    let (enabled, _) = shell.wait(SETTLE, |d| {
        handoff_list(d, &validated.session_id, "enabled") == both
    });
    shell.click("goal-handoff-ship");
    let (checked, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-ship"));
    shell.click("ship-check-cancel");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "ship-check"));
    shell.click("goal-handoff-review");
    let (reviewing, d) = shell.wait(SETTLE, |d| {
        !d["shell"]["review"].is_null() && d["shell"]["route"]["workstream"] == ws.as_str()
    });
    j.guard(
        "with work in the worktree both are enabled, Ship opens the check, and Review changes opens the review",
        enabled && checked && closed && reviewing,
        json!({
            "enabled": handoff_list(&d, &validated.session_id, "enabled"),
            "shipCheck": checked,
            "review": reviewing,
        }),
    );

    j.step("Ship follows one gate: a newer ended implement session outranks an older one still working");
    control(&sandbox, "hold", "");
    let older = io
        .handle()
        .block_on(implement(&mut j, &client, &ws, "Keep going.", "OLDER"));
    let newer = io
        .handle()
        .block_on(implement(&mut j, &client, &ws, "Stop here.", "NEWER"));
    let _ = io.handle().block_on(client.kill_session(newer.clone()));
    let rows = || {
        io.handle()
            .block_on(client.list_sessions(ws.clone()))
            .unwrap_or_default()
    };
    let deadline = Instant::now() + SETTLE;
    let settled = loop {
        let rows = rows();
        let older_working = rows.iter().any(|s| s.id == older && s.working);
        let newer_ended = rows
            .iter()
            .any(|s| s.id == newer && s.state == hyprlayer_core::SessionState::Killed);
        if (older_working && newer_ended) || Instant::now() >= deadline {
            break older_working && newer_ended;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let back = shell.click("review-back");
    let (chat, _) = shell.wait(SETTLE, |d| d["shell"]["review"].is_null());
    // The sessions started over RPC may have taken the focus.
    let refocused = back && chat && open_session(&mut shell, &validated.session_id);
    let (enabled, _) = shell.wait(SETTLE, |d| {
        handoff_list(d, &validated.session_id, "enabled").contains(&"goal-handoff-ship".to_string())
            && d["shell"]["changes"]["ship"]["ready"] == true
            && painted(d, "goal-handoff-ship")
    });
    shell.click("goal-handoff-ship");
    let (checked, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-ship"));
    shell.click("ship-check-cancel");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, "ship-check"));
    clear(&sandbox, "hold");
    control(&sandbox, "release", "");
    j.guard(
        "as Tauri's gate reads the newest implement session, Ship is enabled on the card and in the Changes panel, and the press opens the check",
        settled && refocused && enabled && checked && closed,
        json!({
            "settled": settled,
            "enabled": handoff_list(&d, &validated.session_id, "enabled"),
            "panel": d["shell"]["changes"]["ship"],
            "shipCheck": checked,
        }),
    );

    j.step("the hand-off's Ship shows busy while a ship starts");
    let (ready, _) = shell.wait(SETTLE, |d| {
        handoff_list(d, &validated.session_id, "enabled").contains(&"goal-handoff-ship".to_string())
            && painted(d, "goal-handoff-ship")
    });
    let checked =
        shell.click("goal-handoff-ship") && shell.wait(SETTLE, |d| painted(d, "ship-check-ship")).0;
    shell.link().stalled.store(true, Relaxed);
    let shipped = shell.click("ship-check-ship");
    let (busy, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == true
            && painted(d, "goal-handoff-ship:spinner")
            && handoff_list(d, &validated.session_id, "busy") == ["goal-handoff-ship"]
    });
    shell.link().stalled.store(false, Relaxed);
    let (done, _) = shell.wait(GOAL_WAIT, |d| {
        d["shell"]["changes"]["ship"]["shipping"] == false
    });
    j.guard(
        "Ship draws its spinner until the Ship session has started",
        ready && checked && shipped && busy && done,
        json!({
            "ship": d["shell"]["changes"]["ship"],
            "busy": handoff_list(&d, &validated.session_id, "busy"),
        }),
    );

    j.step("a goal out of view posts once as it pauses for a human, waits on an ask or fails; met in view posts nothing");
    let watch = |shell: &mut Shell, from: usize| {
        let (told, d) = shell.wait(SETTLE, |d| notified(d).len() > from);
        (told, notified_since(&d, from))
    };
    control(&sandbox, "needs-human", "");
    let from = notified(&shell.dump()).len();
    let human = io
        .handle()
        .block_on(start_checked(&mut j, &client, &ws, "false", "HUMAN"));
    let paused = wait_goal(&io, &client, &human.id, |g| g.status != GoalStatus::Running);
    clear(&sandbox, "needs-human");
    let (told_paused, pause_posts) = watch(&mut shell, from);
    control(&sandbox, "ask", "");
    let from = notified(&shell.dump()).len();
    let asking = io
        .handle()
        .block_on(start_checked(&mut j, &client, &ws, "false", "ASKING"));
    let waiting = wait_goal(&io, &client, &asking.id, |g| {
        g.step == Some(GoalStep::Waiting)
    });
    clear(&sandbox, "ask");
    let (told_waiting, wait_posts) = watch(&mut shell, from);
    let from = notified(&shell.dump()).len();
    let broken = io
        .handle()
        .block_on(start_checked(&mut j, &client, &ws, "sleep 5", "BROKEN"));
    let failed = wait_met(&io, &client, &broken.id);
    let (told_failed, fail_posts) = watch(&mut shell, from);
    let statuses: Vec<_> = [&paused, &waiting, &failed]
        .iter()
        .map(|d| {
            d.as_ref()
                .map(|d| (d.goal.status.as_str(), d.goal.step.map(GoalStep::as_str)))
        })
        .collect();
    j.guard(
        "a human pause, an ask and broken checks each post Tauri's title once",
        paused
            .as_ref()
            .is_some_and(|d| d.goal.status == GoalStatus::Paused)
            && told_paused
            && titles(&pause_posts) == ["Hand off: Goal needs you: a decision is needed"]
            && waiting
                .as_ref()
                .is_some_and(|d| d.goal.step == Some(GoalStep::Waiting))
            && told_waiting
            && wait_posts == [("Hand off: Goal needs you".into(), "Bash".into())]
            && failed
                .as_ref()
                .is_some_and(|d| d.goal.status == GoalStatus::Failed)
            && told_failed
            && titles(&fail_posts) == ["Hand off: Goal failed: checks broken"],
        json!({
            "statuses": statuses,
            "paused": pause_posts,
            "waiting": wait_posts,
            "failed": titles(&fail_posts),
        }),
    );
    // Held at its first turn, so its tab is shown before the check meets it.
    let left = shell.dump()["shell"]["review"].is_null()
        || (shell.click("review-back") && shell.wait(SETTLE, |d| d["shell"]["review"].is_null()).0);
    control(&sandbox, "hold", "");
    let shown_goal = io
        .handle()
        .block_on(start_checked(&mut j, &client, &ws, "true", "SHOWN"));
    let opened = open_session(&mut shell, &shown_goal.session_id);
    let (in_view, _) = shell.wait(SETTLE, |d| !session(d, &shown_goal.session_id).is_null());
    shell.set_active(true);
    let from = notified(&shell.dump()).len();
    clear(&sandbox, "hold");
    control(&sandbox, "release", "");
    let met_shown = wait_met(&io, &client, &shown_goal.id);
    let (carded, d) = shell.wait(SETTLE, |d| {
        card(d, &shown_goal.session_id)["status"] == "met"
    });
    let quiet = notified_since(&d, from);
    j.guard(
        "met while its tab is shown and the window active, nothing posts",
        left && opened
            && in_view
            && met_shown
                .as_ref()
                .is_some_and(|d| d.goal.status == GoalStatus::Met)
            && carded
            && quiet.is_empty(),
        json!({
            "opened": left && opened && in_view,
            "status": met_shown.as_ref().map(|d| d.goal.status.as_str()),
            "card": carded,
            "posted": titles(&quiet),
        }),
    );

    j.step("a goal paused by harness crashes opens from the sessions popover on its transcript, and a reply relaunches it");
    control(&sandbox, "crash", "");
    let crashing = io
        .handle()
        .block_on(start_checked(&mut j, &client, &ws, "false", "CRASHED"));
    let paused = wait_goal(&io, &client, &crashing.id, |g| {
        g.status != GoalStatus::Running
    });
    clear(&sandbox, "crash");
    let state = io.handle().block_on(async {
        (client
            .list_sessions(ws.clone())
            .await
            .ok()
            .into_iter()
            .flatten())
        .find(|s| s.id == crashing.session_id)
        .map(|s| s.state.as_str().to_string())
    });
    let opened = open_session(&mut shell, &crashing.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        let view = session(d, &crashing.session_id);
        view["rows"].as_array().is_some_and(|r| !r.is_empty()) && painted(d, "composer:input")
    });
    j.guard(
        "the crash-paused session's tab shows its transcript and composer, not a blank placeholder",
        paused.as_ref().is_some_and(|d| {
            d.goal.status == GoalStatus::Paused
                && d.goal.pause_reason == Some(GoalPauseReason::HarnessCrashes)
        }) && opened
            && shown,
        json!({
            "pauseReason": paused.as_ref().and_then(|d| d.goal.pause_reason).map(GoalPauseReason::as_str),
            "state": state,
            "opened": opened,
            "view": !session(&d, &crashing.session_id).is_null(),
        }),
    );
    shell.click("composer:input");
    shell.type_text("E2E_REPLY_AFTER_CRASH");
    shell.key("enter");
    let replied = io.handle().block_on(async {
        let deadline = Instant::now() + SETTLE;
        loop {
            let live = (client
                .list_active_sessions()
                .await
                .ok()
                .into_iter()
                .flatten())
            .any(|a| a.session.id == crashing.session_id);
            if live || Instant::now() > deadline {
                return live;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    j.guard(
        "a reply from that composer relaunches the session",
        replied,
        json!({ "live": replied }),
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
