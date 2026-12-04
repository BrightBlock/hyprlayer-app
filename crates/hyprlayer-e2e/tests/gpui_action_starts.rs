//! How the app actions start through the GPUI shell, against `goal_stub`'s claude: the met goal's
//! Validate plan when the server refuses the start, then, with the multiplexer's CLI default and a
//! claude-code stub, Validate plan, Approve & build, a prompt's shortcut and a review's Resend each
//! in its own title-locked agent tab, as `launchActionInCli` runs them, an agent that fails to
//! launch, the delivered round's Back to chat, codex as the default engine, which takes prompts but
//! no stage action, and the aside's Plan footer at 1400 and 1180.
//! Needs `--features gpui`.
#![cfg(unix)] // windows: the goal's checks are POSIX shell

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{Goal, GoalDetail, GoalSpec, GoalStatus};
use hyprlayer_core::models::review::ReviewVerdict;
use hyprlayer_core::pipeline::{self, ActionPromptBodies};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::runtime::reviews::SubmitReviewRequest;
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::library::DOC;
use hyprlayer_desktop::features::review::flow::FAIL_VALIDATE_STARTS;
use hyprlayer_desktop::features::terminal::FAIL_ACTION_LAUNCHES;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_e2e::agent_stub::{
    delivered, install, launch_log, lines, set_engine, update_settings, PTY_CLAUDE,
};
use hyprlayer_e2e::desktop::{mac, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control};
use hyprlayer_e2e::plans::{plan_session, shared_thoughts};
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const GOAL_WAIT: Duration = Duration::from_secs(120);

const PLAN: &str = "---\ntitle: Counter plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Counter plan\n\n## Phase 1: Count\n\n### Changes Required\n\n- [ ] Raise the counter\n\n\
### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists: `test -f counter.txt`\n";

const PING: &str = "Ping the CLI.";
const ASK: &str = "Rename the counter.";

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
    staged(io, client, ws, Stage::Validate)
}

fn staged(io: &Io, client: &RpcClient, ws: &str, stage: Stage) -> Vec<String> {
    (io.handle().block_on(client.list_sessions(ws.to_string())))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.stage == stage)
        .map(|s| s.id)
        .collect()
}

/// The focused pane's active tab.
fn active(dump: &Value) -> &Value {
    let panes = &dump["shell"]["tabs"];
    (panes["panes"].as_array().into_iter().flatten())
        .find(|p| p["id"] == panes["focused"])
        .and_then(|p| (p["tabs"].as_array().into_iter().flatten()).find(|t| t["id"] == p["active"]))
        .unwrap_or(&Value::Null)
}

/// The keys of the claude-code agent tabs titled `title`.
fn agent_tabs(dump: &Value, title: &str) -> Vec<String> {
    tabs(dump)
        .into_iter()
        .filter(|t| t["kind"] == "terminal" && t["title"] == title)
        .filter_map(|t| t["key"].as_str().map(str::to_string))
        .filter(|key| key.starts_with("agent:claude-code"))
        .collect()
}

/// The terminal of the agent tab titled `title`, once it is the active tab and its PTY runs.
fn agent_opened(shell: &mut Shell, title: &str) -> Option<String> {
    let (shown, d) = shell.wait(SETTLE, |d| {
        let tab = active(d);
        tab["kind"] == "terminal" && tab["title"] == title && tab["view"]["terminalId"].is_string()
    });
    let terminal = active(&d)["view"]["terminalId"]
        .as_str()
        .map(str::to_string);
    terminal.filter(|_| shown)
}

/// A turn whose Write lands `path`, the file the plan session names as its plan.
fn wrote(path: &str) -> String {
    [
        json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu-doc", "name": "Write",
                "input": { "file_path": path, "content": "# notes\n" },
            }]},
            "session_id": "{sid}",
        }),
        json!({
            "type": "user",
            "message": { "role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu-doc", "content": "written",
            }]},
            "session_id": "{sid}",
        }),
    ]
    .map(|line| line.to_string())
    .join("\n")
}

/// `PlanPanel`'s footer is `px-[18px]`.
const FOOTER_PAD: f32 = 18.0;

/// A clipped control records only its visible part, so a whole Approve & build ends the footer's
/// padding in from the aside's right edge.
fn approve_whole(shell: &mut Shell) -> (bool, Value) {
    let (shown, _) = shell.wait(SETTLE, |d| {
        d["shell"]["aside"]["view"] == "plan" && painted(d, "plan-approve")
    });
    let right = |b: gpui::Bounds<gpui::Pixels>| f32::from(b.origin.x + b.size.width);
    let edges = shell
        .bounds_of("plan-approve")
        .zip(shell.bounds_of("changes"));
    let inset = edges.map(|(button, aside)| right(aside) - right(button));
    // Off the golden: the measured inset, for a failure's cause.
    eprintln!("plan-approve inset {inset:?} at {:?}", shell.bounds().size);
    let whole = inset.is_some_and(|i| i >= FOOTER_PAD - 1.0);
    (shown && whole, json!({ "shown": shown, "whole": whole }))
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

    j.step("with the CLI default, Validate plan opens a claude-code tab typing the validate prompt with the plan, and a busy one is focused, not doubled");
    let base = text(&created, "/item/baseBranch");
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    io.handle().block_on(async {
        set_engine(&mut j, &client, "claude-code", &pty_claude, &[]).await;
        update_settings(&mut j, &client, |s| {
            s.multiplexer.enabled = true;
            s.prompts.custom = vec![CustomPrompt {
                id: "e2e-ping".into(),
                name: "Ping".into(),
                body: PING.into(),
                chord: Some("mod+alt+u".into()),
                ..CustomPrompt::default()
            }];
        })
        .await;
    });
    let (cli, d) = shell.wait(SETTLE, |d| d["shell"]["actionEngine"] == "claude-code");
    // Pressed without it, each action would start a native chat.
    assert!(
        cli,
        "the desktop applies the CLI default: {}",
        d["shell"]["actionEngine"]
    );
    let prompt = |workstream: &str, stage: Stage, input: &str, docs: &[String]| {
        let bodies = ActionPromptBodies::default();
        let first = pipeline::pty_prompt(
            stage,
            input,
            &base,
            &bodies,
            Some(Harness::Claude),
            workstream,
        );
        delivered(&pipeline::append_docs(first, docs))
    };
    let typed = |terminal: Option<&str>, expected: &[String]| {
        terminal.is_some_and(|terminal| {
            let stdin = launch_log(&sandbox, terminal).join("stdin.log");
            io.handle()
                .block_on(eventually(SETTLE, || lines(&stdin) == expected))
        })
    };
    let offer = |shell: &mut Shell| {
        open_session(shell, &goal.session_id)
            && shell
                .wait(SETTLE, |d| {
                    painted(d, "goal-handoff-validate")
                        && handoff(d, &goal.session_id)["validating"] == false
                })
                .0
    };
    let offered = offer(&mut shell);
    let pressed = shell.click("goal-handoff-validate");
    let validate = agent_opened(&mut shell, "Validate");
    if let Some(terminal) = &validate {
        j.alias(terminal, "$CLI_VALIDATE");
    }
    let validate_typed = typed(
        validate.as_deref(),
        &prompt(&ws, Stage::Validate, "", std::slice::from_ref(&plan)),
    );
    let native = validations(&io, &client, &ws);
    let validate_tabs = agent_tabs(&shell.dump(), "Validate");
    j.guard(
        "Validate plan opens one claude-code agent tab titled Validate, which receives the validate prompt with the plan, and starts no validate session",
        offered && pressed && validate_typed && native.is_empty() && validate_tabs.len() == 1,
        json!({ "tabs": validate_tabs.len(), "typed": validate_typed, "validations": native.len() }),
    );
    let again = offer(&mut shell) && shell.click("goal-handoff-validate");
    let refocused = agent_opened(&mut shell, "Validate");
    let validate_tabs = agent_tabs(&shell.dump(), "Validate");
    j.guard(
        "a second Validate plan while the first is busy focuses its tab and opens no other",
        again && refocused.is_some() && refocused == validate && validate_tabs.len() == 1,
        json!({ "tabs": validate_tabs.len() }),
    );

    j.step("with the CLI default, Approve & build makes the plan active, then opens a claude-code tab typing the implement prompt with it");
    let draft = shared.join("plans").join("draft.md");
    let body = PLAN.replace("status: active", "status: draft");
    std::fs::write(&draft, body.replace("Counter plan", "Draft plan")).expect("write the draft");
    let on_disk = |path: &std::path::Path| std::fs::read_to_string(path).unwrap_or_default();
    let draft_path = draft.display().to_string();
    // Its own workstream: one with an implement session already tracks the plan instead.
    let built = text(
        &io.handle()
            .block_on(create_workstream(&mut j, &client, &project, "Built")),
        "/item/id",
    );
    j.alias(&built, "$BUILT");
    io.handle()
        .block_on(j.call(
            &client,
            Request::AttachWorkstreamDoc {
                id: built.clone(),
                doc_path: draft_path.clone(),
                role: "plan".into(),
            },
        ))
        .expect("attach_workstream_doc");
    let built_plan = io.handle().block_on(plan_session(
        &mut j,
        &client,
        &built,
        &draft_path,
        "$BUILT_PLAN",
    ));
    let listed = format!("workstreams:{built}");
    shell.wait(SETTLE, |d| painted(d, &listed));
    shell.show_plan(&built, &built_plan);
    let (ready, _) = shell.wait(SETTLE, |d| {
        let approve = &d["shell"]["aside"]["plan"]["approve"];
        painted(d, "plan-build-mode:once")
            && approve["shown"] == true
            && approve["blocked"].is_null()
    });
    // The refused Validate's toast covers the aside's buttons.
    shell.click("toast:dismiss");
    shell.click("plan-build-mode:once");
    let approved = shell.click("plan-approve");
    let implement = agent_opened(&mut shell, "Implement");
    if let Some(terminal) = &implement {
        j.alias(terminal, "$CLI_IMPLEMENT");
    }
    let implement_typed = typed(
        implement.as_deref(),
        &prompt(
            &built,
            Stage::Implement,
            "",
            std::slice::from_ref(&draft_path),
        ),
    );
    let native = staged(&io, &client, &built, Stage::Implement).len();
    let activated = on_disk(&draft).contains("status: active");
    j.guard(
        "the plan reads active, and one claude-code agent tab titled Implement receives the implement prompt with it, with no implement session started",
        ready && approved && activated && implement_typed && native == 0,
        json!({ "activated": activated, "typed": implement_typed, "implementSessions": native }),
    );

    j.step("with the CLI default, a prompt's shortcut opens a claude-code tab typing its text");
    shell.open_doc_tab(&ws, &draft_path);
    let (planned, d) = shell.wait(SETTLE, |d| active(d)["kind"] == DOC);
    // The chord runs in the shown workstream, the one holding the plan's doc tab.
    let here = text(&d, "/shell/route/workstream");
    let generals = staged(&io, &client, &here, Stage::General).len();
    shell.key(&keymap::keystroke("mod+alt+u", mac()));
    let ping = agent_opened(&mut shell, "Ping");
    if let Some(terminal) = &ping {
        j.alias(terminal, "$CLI_PING");
    }
    let ping_typed = typed(ping.as_deref(), &prompt(&ws, Stage::General, PING, &[]));
    let (started, d) = shell.wait(SETTLE, |d| {
        d["shell"]["prompts"]["last"] == json!({ "title": "Ping", "outcome": "started" })
    });
    let native = staged(&io, &client, &here, Stage::General).len() - generals;
    j.guard(
        "one claude-code agent tab titled Ping receives the prompt's text, and no general session starts",
        planned && started && ping_typed && agent_tabs(&d, "Ping").len() == 1 && native == 0,
        json!({ "last": d["shell"]["prompts"]["last"], "typed": ping_typed, "generalSessions": native }),
    );

    j.step("with the CLI default, an action whose agent fails to launch says it didn't start and closes its tab");
    shell.open_doc_tab(&ws, &draft_path);
    let (planned, _) = shell.wait(SETTLE, |d| active(d)["kind"] == DOC);
    FAIL_ACTION_LAUNCHES.store(1, Relaxed);
    shell.key(&keymap::keystroke("mod+alt+u", mac()));
    let (failed, d) = shell.wait(SETTLE, |d| {
        toast(d)["message"] == "Ping didn't start"
            && d["shell"]["prompts"]["last"] == json!({ "title": "Ping", "outcome": "failed" })
    });
    FAIL_ACTION_LAUNCHES.store(0, Relaxed);
    let shown = json!({ "message": toast(&d)["message"], "body": toast(&d)["body"] });
    let (closed, d) = shell.wait(SETTLE, |d| agent_tabs(d, "Ping").len() == 1);
    j.guard(
        "the toast reads Ping didn't start, the prompt's run fails, and its new tab closes",
        planned
            && failed
            && closed
            && shown["body"] == "Claude Code failed to launch. Check that it is installed.",
        json!({ "toast": shown, "last": d["shell"]["prompts"]["last"], "pingTabs": agent_tabs(&d, "Ping").len() }),
    );

    j.step("with the CLI default, Resend on a change request no session holds opens a claude-code Review tab typing it, and marks the round");
    let reviewed = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Reviewed"));
    let other = text(&reviewed, "/item/id");
    j.alias(&other, "$REVIEWED");
    io.handle()
        .block_on(j.call(
            &client,
            Request::SubmitReview {
                req: SubmitReviewRequest {
                    workstream_id: other.clone(),
                    verdict: ReviewVerdict::RequestChanges,
                    summary: Some(ASK.into()),
                },
            },
        ))
        .expect("submit_review");
    let round = || {
        io.handle()
            .block_on(client.get_review(other.clone()))
            .ok()
            .and_then(|r| r.rounds.last().cloned())
    };
    let message = round().and_then(|r| r.message).unwrap_or_default();
    let row = format!("workstreams:{other}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(other)
    });
    shell.chord("ws.review");
    let (undelivered, _) = shell.wait(SETTLE, |d| painted(d, "review-resend"));
    let resent = shell.click("review-resend");
    let review = agent_opened(&mut shell, "Review");
    if let Some(terminal) = &review {
        j.alias(terminal, "$CLI_REVIEW");
    }
    let review_typed = typed(
        review.as_deref(),
        &prompt(&other, Stage::General, &message, &[]),
    );
    let deadline = Instant::now() + SETTLE;
    while !round().is_some_and(|r| r.delivered) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let marked = round().is_some_and(|r| r.delivered);
    let native = io
        .handle()
        .block_on(client.list_sessions(other.clone()))
        .unwrap_or_default();
    j.guard(
        "one claude-code agent tab titled Review receives the change request, the round is marked delivered, and no session starts",
        undelivered && resent && review_typed && marked && native.is_empty() && message.contains(ASK),
        json!({ "typed": review_typed, "delivered": marked, "sessions": native.len() }),
    );

    j.step("the delivered round's toast offers Back to chat, which closes the review");
    let (offered, d) = shell.wait(SETTLE, |d| {
        toast(d)["message"]
            .as_str()
            .is_some_and(|m| m.contains(" sent to "))
    });
    let shown = json!({ "message": toast(&d)["message"], "action": toast(&d)["action"] });
    let back = offered && shown["action"] == "Back to chat" && shell.click("toast:action");
    let (closed, d) = shell.wait(SETTLE, |d| d["shell"]["review"].is_null());
    j.guard(
        "the toast reads its comments sent to the agent with a Back to chat button, which shows the panes again",
        back && closed,
        json!({ "toast": shown, "reviewShown": !d["shell"]["review"].is_null() }),
    );

    j.step("each action's agent tab holds its title, as `launchActionInCli` opens it locked");
    let locked = shell.nav(|n, _, _| {
        ["Validate", "Implement", "Ping", "Review"].map(|title| {
            let held: Vec<bool> = (n.state.tabs.values())
                .flat_map(|t| t.tabs.iter().map(|t| &t.spec))
                .filter(|s| s.title == title)
                .filter(|s| (s.key.as_deref()).is_some_and(|k| k.starts_with("agent:claude-code")))
                .map(|s| s.title_locked)
                .collect();
            (title, held)
        })
    });
    j.guard(
        "the Validate, Implement, Ping and Review tabs are title-locked, so a PTY's title won't rename them",
        locked.iter().all(|(_, held)| !held.is_empty() && held.iter().all(|l| *l)),
        json!(locked.iter().cloned().collect::<std::collections::BTreeMap<_, _>>()),
    );

    j.step("with codex the default engine, Validate plan starts its native session, and a prompt still opens a codex tab");
    io.handle().block_on(async {
        set_engine(&mut j, &client, "codex", &pty_claude, &[]).await;
        update_settings(&mut j, &client, |s| {
            s.multiplexer.default_engine_id = "codex".into();
        })
        .await;
    });
    let (applied, _) = shell.wait(SETTLE, |d| d["shell"]["actionEngine"] != "claude-code");
    shell.open_doc_tab(&ws, &draft_path);
    let (planned, _) = shell.wait(SETTLE, |d| active(d)["kind"] == DOC);
    shell.key(&keymap::keystroke("mod+alt+u", mac()));
    let (pinged, _) = shell.wait(SETTLE, |d| {
        let tab = active(d);
        tab["title"] == "Ping"
            && (tab["key"].as_str()).is_some_and(|k| k.starts_with("agent:codex"))
            && d["shell"]["prompts"]["last"] == json!({ "title": "Ping", "outcome": "started" })
    });
    let before = validations(&io, &client, &ws).len();
    let offered = offer(&mut shell);
    let pressed = shell.click("goal-handoff-validate");
    let deadline = Instant::now() + SETTLE;
    while validations(&io, &client, &ws).len() == before && Instant::now() < deadline {
        shell.wait(Duration::from_millis(200), |_| false);
    }
    let native = validations(&io, &client, &ws).len() - before;
    let d = shell.dump();
    let validate_tabs = (tabs(&d).into_iter())
        .filter(|t| t["kind"] == "terminal" && t["title"] == "Validate")
        .count();
    j.guard(
        "Validate plan starts one native validate session and opens no agent tab, as `actionEngine` keeps stage actions on claude-code, while Ping opens a codex tab",
        applied && planned && pinged && offered && pressed && native == 1 && validate_tabs == 1,
        json!({ "pingOnCodex": pinged, "validations": native, "validateTabs": validate_tabs }),
    );

    j.step("the aside's Plan footer shows Approve & build whole beside a long counts line, at 1400 and at 1180");
    let aside = text(
        &io.handle()
            .block_on(create_workstream(&mut j, &client, &project, "Aside")),
        "/item/id",
    );
    j.alias(&aside, "$ASIDE");
    let checked = shared.join("plans").join("checked.md");
    let manual = format!("{body}#### Manual Verification:\n- [ ] The counter reads right\n");
    std::fs::write(&checked, manual.replace("Counter plan", "Checked plan"))
        .expect("write the checked draft");
    let checked = checked.display().to_string();
    // The plan session writes the draft, so its aside offers the plan with Approve & build.
    control(&sandbox, "script", &wrote(&checked));
    let planning = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                aside.clone(),
                Stage::Plan,
                "E2E_PLAN".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("launch_and_converse");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    j.alias(&planning, "$ASIDE_SESSION");
    shell.resize(1400.0, 860.0);
    let row = format!("workstreams:{aside}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let opened = open_session(&mut shell, &planning)
        && shell.wait(SETTLE, |d| painted(d, "aside-view:plan")).0
        && shell.click("aside-view:plan");
    let wide = approve_whole(&mut shell);
    shell.resize(1180.0, 620.0);
    let narrow = approve_whole(&mut shell);
    goal_stub::clear(&sandbox, "script");
    j.guard(
        "Approve & build ends the footer's padding in from the aside's edge, unclipped, at both sizes",
        opened && wide.0 && narrow.0,
        json!({ "1400": wide.1, "1180": narrow.1 }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
