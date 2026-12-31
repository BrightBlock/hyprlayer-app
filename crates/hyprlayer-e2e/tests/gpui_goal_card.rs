//! The ended goal's card (`GoalFinishedCard`) in a GPUI session tab, against `goal_stub`'s claude:
//! paused needing you (Reply and resume, also through a requeued send, Resume, Stop), stopped, stopped at its limit and failed,
//! each with its buttons acting. Needs `--features gpui`.

use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{
    Goal, GoalCheck, GoalDetail, GoalLimits, GoalSource, GoalSpec, GoalStatus,
};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::session::model;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{Shell, notified, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control};
use hyprlayer_e2e::shell::file_exists;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const GOAL_WAIT: Duration = Duration::from_secs(120);

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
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
    &session(dump, id)["goalCard"]
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_string))
        .collect()
}

fn buttons(dump: &Value, id: &str) -> Vec<String> {
    strings(&card(dump, id)["buttons"])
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

fn spec(condition: &str, check: GoalCheck, max_iterations: u32) -> GoalSpec {
    GoalSpec {
        condition: condition.into(),
        work_prompt: "Work toward the goal.".into(),
        source: GoalSource::Composer,
        source_ref: None,
        source_phase: None,
        checks: vec![check],
        limits: GoalLimits {
            max_iterations,
            max_cost_usd: Some(10.0),
            max_tokens: None,
            max_active_secs: 3600,
        },
    }
}

fn command(command: &str, timeout_secs: u32) -> GoalCheck {
    GoalCheck::Command {
        command: command.into(),
        timeout_secs,
        label: None,
        cwd: None,
        phases: vec![],
    }
}

fn start(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    ws: &str,
    spec: GoalSpec,
    alias: &str,
) -> Goal {
    let request = Request::StartGoal {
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
    };
    let started = io
        .handle()
        .block_on(j.call(client, request))
        .expect("start_goal");
    let goal: Goal = serde_json::from_value(started).expect("start_goal answers a goal");
    j.alias(&goal.id, format!("${alias}_GOAL"));
    j.alias(&goal.session_id, format!("${alias}_SESSION"));
    goal
}

fn wait_goal(
    io: &Io,
    client: &RpcClient,
    goal: &str,
    done: impl Fn(&Goal) -> bool,
) -> Option<Goal> {
    let deadline = Instant::now() + GOAL_WAIT;
    loop {
        let detail: Option<GoalDetail> =
            io.handle().block_on(client.get_goal(goal.to_string())).ok();
        let goal = detail.map(|d| d.goal);
        if goal.as_ref().is_some_and(&done) || Instant::now() >= deadline {
            return goal;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `wait_goal` with the desktop running: a reply's resume goes out once the desktop sees it land.
fn wait_goal_live(
    shell: &mut Shell,
    io: &Io,
    client: &RpcClient,
    goal: &str,
    done: impl Fn(&Goal) -> bool,
) -> Option<Goal> {
    let read = || {
        io.handle()
            .block_on(client.get_goal(goal.to_string()))
            .ok()
            .map(|d: GoalDetail| d.goal)
    };
    shell.wait(GOAL_WAIT, |_| read().as_ref().is_some_and(&done));
    read()
}

/// Brings the session watch's next poll forward; its timer runs on the io thread's wall clock.
fn poll_now(shell: &mut Shell) {
    let desktop = shell.desktop.clone();
    shell.cx.update(|cx| {
        desktop
            .read(cx)
            .watch
            .clone()
            .update(cx, |w, _| w.schedule())
    });
}

/// Opens or focuses a session's tab from the status bar's sessions popover.
fn open_session(shell: &mut Shell, id: &str) -> bool {
    let row = format!("sessions:{id}");
    if !painted(&shell.dump(), "sessions-popover") {
        shell.click("status-sessions");
    }
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

fn tab_ids(dump: &Value, kind: &str) -> Vec<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| {
            let tabs = p["tabs"].as_array().into_iter().flatten();
            tabs.filter(move |t| t["kind"] == kind)
                .map(move |t| format!("tab:{}:{}", p["id"], t["id"]))
        })
        .collect()
}

fn close_tab(shell: &mut Shell, kind: &str) -> bool {
    let ids = tab_ids(&shell.dump(), kind);
    ids.first()
        .is_some_and(|tab| shell.click(tab) && shell.chord("tab.close").1)
}

/// Presses `button` and waits for the goal sheet it opens, then closes the sheet.
fn sheet(shell: &mut Shell, button: &str) -> (bool, Value) {
    let pressed = shell.click(button);
    let (opened, d) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let g = view(&d, "goal").clone();
    let closed = close_tab(shell, "goal") && shell.wait(SETTLE, |d| view(d, "goal").is_null()).0;
    (pressed && opened && closed, g)
}

#[test]
fn gpui_goal_card() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_goal_card", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Goal card"));
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));

    control(&sandbox, "needs-human", "");
    let asking = start(
        &mut j,
        &io,
        &client,
        &ws,
        spec(
            "E2E_GOAL_ASK",
            command(&file_exists("goal-done.txt"), 60),
            5,
        ),
        "ASK",
    );
    let paused = wait_goal(&io, &client, &asking.id, |g| {
        g.status != GoalStatus::Running
    });

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("a goal paused on the agent's question shows the needs-you card");
    let opened = open_session(&mut shell, &asking.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &asking.session_id)["status"] == "paused"
    });
    let c = card(&d, &asking.session_id);
    j.guard(
        "Goal paused, needs you: the agent's question, Reply and resume, Resume and Stop",
        paused
            .as_ref()
            .is_some_and(|g| g.status == GoalStatus::Paused)
            && opened
            && shown
            && c["title"] == "Goal paused, needs you"
            && c["tone"] == "ask"
            && c["icon"] == "warning"
            && c["body"] == "which database?"
            && painted(&d, "goal-card")
            && buttons(&d, &asking.session_id)
                == ["goal-card-reply", "goal-card-resume", "goal-card-stop"],
        json!({ "card": c }),
    );

    j.step("Resume resumes the goal, whose next iteration asks again");
    let pressed = shell.click("goal-card-resume");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(false);
    let again = wait_goal(&io, &client, &asking.id, |g| {
        g.status == GoalStatus::Paused && g.iteration == 2
    });
    let needs = |d: &Value| {
        (notified(d).into_iter())
            .map(|(title, _)| title)
            .find(|title| title.contains("Goal needs you"))
    };
    let (_, d) = shell.wait(SETTLE, |d| needs(d).is_some());
    let notice = needs(&d).unwrap_or_default();
    shell.click_notification(&notice);
    let raised = shell
        .wait(SETTLE, |d| !card(d, &asking.session_id).is_null())
        .0
        && shell.is_active();
    j.guard(
        "the notification of its pause opens it",
        raised,
        json!({ "notice": notice, "opened": raised }),
    );
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &asking.session_id)["status"] == "paused"
            && card(d, &asking.session_id)["body"] == "which database?"
    });
    j.guard(
        "the goal runs a second iteration and pauses on the question again",
        pressed && again.is_some() && shown,
        json!({
            "status": again.as_ref().map(|g| g.status.as_str()),
            "iteration": again.as_ref().map(|g| g.iteration),
            "card": card(&d, &asking.session_id)["title"],
        }),
    );

    j.step("Reply and resume sends the reply from the composer, then resumes the goal");
    clear(&sandbox, "needs-human");
    std::fs::write(worktree.join("goal-done.txt"), "done\n").expect("write the done file");
    let pressed = shell.click("goal-card-reply");
    shell.type_text("E2E_REPLY use sqlite");
    let (typed, _) = shell.wait(SETTLE, |d| {
        session(d, &asking.session_id)["composer"]["text"] == "E2E_REPLY use sqlite"
    });
    shell.key("enter");
    let met = wait_goal(&io, &client, &asking.id, |g| g.status == GoalStatus::Met);
    let (shown, d) = shell.wait(SETTLE, |d| card(d, &asking.session_id)["status"] == "met");
    let replied = io
        .handle()
        .block_on(client.get_goal(asking.id.clone()))
        .ok()
        .is_some_and(|d| d.goal.status == GoalStatus::Met);
    j.guard(
        "the composer takes the reply, it is sent, and the resumed goal's checks pass",
        pressed
            && typed
            && met.is_some_and(|g| g.status == GoalStatus::Met)
            && replied
            && shown
            && card(&d, &asking.session_id)["title"] == "Goal met",
        json!({
            "typed": typed,
            "status": card(&d, &asking.session_id)["status"],
            "title": card(&d, &asking.session_id)["title"],
        }),
    );

    let ignored = shell.click_dismisses(&notice);
    shell.set_active(true);
    j.guard(
        "once the goal is over, a click on that notification only dismisses it",
        ignored,
        json!({ "ignored": ignored }),
    );
    shell.click(&project_row);
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("a Reply and resume whose send comes back to the queue resumes the goal once the resend lands");
    let done = worktree.join("goal-done.txt");
    std::fs::remove_file(&done).expect("remove the done file");
    control(&sandbox, "needs-human", "");
    let requeue = start(
        &mut j,
        &io,
        &client,
        &ws,
        spec(
            "E2E_GOAL_REQUEUE",
            command(&file_exists("goal-done.txt"), 60),
            5,
        ),
        "REQUEUE",
    );
    let paused = wait_goal(&io, &client, &requeue.id, |g| {
        g.status != GoalStatus::Running
    });
    clear(&sandbox, "needs-human");
    std::fs::write(&done, "done\n").expect("write the done file");
    let opened = open_session(&mut shell, &requeue.session_id);
    let (shown, _) = shell.wait(SETTLE, |d| {
        card(d, &requeue.session_id)["status"] == "paused" && painted(d, "goal-card-reply")
    });
    model::FAIL_SENDS
        .lock()
        .expect("the send switch")
        .push("session_not_found");
    let pressed = shell.click("goal-card-reply");
    shell.type_text("E2E_REPLY requeued");
    let (typed, _) = shell.wait(SETTLE, |d| {
        session(d, &requeue.session_id)["composer"]["text"] == "E2E_REPLY requeued"
    });
    shell.key("enter");
    let refused = shell
        .wait(SETTLE, |_| {
            model::FAIL_SENDS.lock().is_ok_and(|codes| codes.is_empty())
        })
        .0;
    let reply = || {
        user_lines(&sandbox, &requeue.session_id)
            .iter()
            .filter(|l| l.as_str() == "E2E_REPLY requeued")
            .count()
    };
    // The requeued reply goes out again on the session's own flush, which only a watch poll's
    // reply runs; its timer backs off to a minute, so each round brings the poll forward.
    let deadline = Instant::now() + SETTLE;
    let resent = loop {
        poll_now(&mut shell);
        let (sent, _) = shell.wait(Duration::from_secs(1), |_| reply() == 1);
        if sent || Instant::now() >= deadline {
            break sent;
        }
    };
    let met = wait_goal_live(&mut shell, &io, &client, &requeue.id, |g| {
        g.status == GoalStatus::Met
    });
    let (resumed, d) = shell.wait(SETTLE, |d| {
        card(d, &requeue.session_id)["status"] == "met"
            && session(d, &requeue.session_id)["queued"]
                .as_array()
                .is_some_and(Vec::is_empty)
    });
    j.guard(
        "the refused reply goes back to the queue and out again, and its landing resumes the goal to met",
        paused
            .as_ref()
            .is_some_and(|g| g.status == GoalStatus::Paused)
            && opened
            && shown
            && pressed
            && typed
            && refused
            && resent
            && reply() == 1
            && met.is_some_and(|g| g.status == GoalStatus::Met)
            && resumed,
        json!({
            "replies": reply(),
            "status": card(&d, &requeue.session_id)["status"],
            "queued": session(&d, &requeue.session_id)["queued"].as_array().map(Vec::len),
        }),
    );

    j.step("Stop ends a paused goal, and the stopped line offers Start again");
    std::fs::remove_file(worktree.join("goal-done.txt")).expect("remove the done file");
    control(&sandbox, "needs-human", "");
    let stopping = start(
        &mut j,
        &io,
        &client,
        &ws,
        spec(
            "E2E_GOAL_STOP",
            command(&file_exists("goal-done.txt"), 60),
            5,
        ),
        "STOP",
    );
    let paused = wait_goal(&io, &client, &stopping.id, |g| {
        g.status == GoalStatus::Paused
    });
    clear(&sandbox, "needs-human");
    let opened = open_session(&mut shell, &stopping.session_id);
    let (offered, _) = shell.wait(SETTLE, |d| {
        buttons(d, &stopping.session_id).contains(&"goal-card-stop".to_string())
            && painted(d, "goal-card-stop")
    });
    let pressed = shell.click("goal-card-stop");
    let stopped = wait_goal(&io, &client, &stopping.id, |g| {
        g.status == GoalStatus::Stopped
    });
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &stopping.session_id)["status"] == "stopped"
    });
    let c = card(&d, &stopping.session_id).clone();
    j.guard(
        "the goal stops, and its card is the Goal stopped line with Start again",
        paused.is_some()
            && opened
            && offered
            && pressed
            && stopped.is_some_and(|g| g.status == GoalStatus::Stopped)
            && shown
            && c["title"] == "Goal stopped"
            && c["icon"] == "goal"
            && buttons(&d, &stopping.session_id) == ["goal-card-start-again"],
        json!({ "card": c }),
    );
    let (opened, g) = sheet(&mut shell, "goal-card-start-again");
    j.guard(
        "Start again opens the goal sheet on the stopped goal's spec",
        opened && g["mode"] == "start" && g["fields"]["condition"] == "E2E_GOAL_STOP",
        json!({ "mode": g["mode"], "condition": g["fields"]["condition"] }),
    );

    j.step("a goal at its iteration limit offers Extend, Start again and Take over");
    let limited = start(
        &mut j,
        &io,
        &client,
        &ws,
        spec("E2E_GOAL_LIMIT", command("exit 1", 60), 1),
        "LIMIT",
    );
    let exhausted = wait_goal(&io, &client, &limited.id, |g| {
        g.status != GoalStatus::Running
    });
    let opened = open_session(&mut shell, &limited.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &limited.session_id)["status"] == "exhausted"
            && card(d, &limited.session_id)["body"]
                .as_str()
                .is_some_and(|b| b.contains("last:"))
    });
    let c = card(&d, &limited.session_id).clone();
    j.guard(
        "Goal stopped at its limit: iterations of the cap, spend and the last check; Extend, Start again and Take over",
        exhausted.is_some_and(|g| g.status == GoalStatus::Exhausted)
            && opened
            && shown
            && c["title"] == "Goal stopped at its limit"
            && c["tone"] == "neutral"
            && c["icon"] == "paused"
            && c["body"].as_str().is_some_and(|b| b.starts_with("1 of 1 iterations · $"))
            && buttons(&d, &limited.session_id)
                == ["goal-card-extend", "goal-card-start-again", "goal-card-take-over"],
        json!({ "card": c }),
    );
    let (opened, g) = sheet(&mut shell, "goal-card-extend");
    j.guard(
        "Extend opens the goal sheet to extend this goal",
        opened && g["mode"] == "extend",
        json!({ "mode": g["mode"] }),
    );
    let refocused = open_session(&mut shell, &limited.session_id);
    let pressed = shell.wait(SETTLE, |d| painted(d, "goal-card-take-over")).0
        && shell.click("goal-card-take-over");
    shell.type_text("E2E_TAKEOVER");
    let (taken, d) = shell.wait(SETTLE, |d| {
        card(d, &limited.session_id).is_null()
            && session(d, &limited.session_id)["composer"]["text"] == "E2E_TAKEOVER"
    });
    j.guard(
        "Take over puts the card away and the composer takes the typing",
        refocused && pressed && taken,
        json!({
            "card": card(&d, &limited.session_id),
            "composer": session(&d, &limited.session_id)["composer"]["text"],
        }),
    );

    j.step("a goal whose checks keep breaking fails, offering Start again and Take over");
    let broken = start(
        &mut j,
        &io,
        &client,
        &ws,
        spec("E2E_GOAL_FAIL", command("sleep 5", 1), 10),
        "FAIL",
    );
    let failed = wait_goal(&io, &client, &broken.id, |g| {
        g.status != GoalStatus::Running
    });
    let opened = open_session(&mut shell, &broken.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        card(d, &broken.session_id)["status"] == "failed"
    });
    let c = card(&d, &broken.session_id).clone();
    j.guard(
        "Goal failed: checks broken, in the failed tone, with Start again and Take over",
        failed.is_some_and(|g| g.status == GoalStatus::Failed)
            && opened
            && shown
            && c["title"] == "Goal failed: checks broken"
            && c["tone"] == "failed"
            && c["icon"] == "failed"
            && c["body"]
                .as_str()
                .is_some_and(|b| b.starts_with("3 of 10 iterations · $"))
            && buttons(&d, &broken.session_id) == ["goal-card-start-again", "goal-card-take-over"],
        json!({ "card": c }),
    );
    let (opened, g) = sheet(&mut shell, "goal-card-start-again");
    j.guard(
        "Start again opens the goal sheet on the failed goal's spec",
        opened && g["mode"] == "start" && g["fields"]["condition"] == "E2E_GOAL_FAIL",
        json!({ "mode": g["mode"], "condition": g["fields"]["condition"] }),
    );

    j.step("the sessions end");
    let failures = io.handle().block_on(async {
        let mut failures = Vec::new();
        for active in client.list_active_sessions().await.unwrap_or_default() {
            if active.workstream.id == ws
                && let Err(e) = client.kill_session(active.session.id).await
            {
                failures.push(format!("kill_session: {}", e.code));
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
