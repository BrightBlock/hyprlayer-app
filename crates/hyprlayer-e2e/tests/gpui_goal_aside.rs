//! The aside's Goal view (`GoalAside`), the transcript's iteration dividers and check strips, and
//! the status bar's goal chip in a GPUI session tab, against `goal_stub`'s claude: a running goal
//! opens the aside, Details picks an iteration, and the aside's controls pause, resume and stop it.
//! Needs `--features gpui`.
#![cfg(unix)] // windows: the goal's checks are POSIX shell

use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{
    Goal, GoalCheck, GoalDetail, GoalLimits, GoalSource, GoalSpec, GoalStatus, GoalStep,
};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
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

fn session<'a>(dump: &'a Value, id: &str) -> &'a Value {
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == "session" && t["key"] == id)
        .map_or(&Value::Null, |t| &t["view"])
}

fn aside(dump: &Value) -> &Value {
    &dump["shell"]["aside"]
}

fn goal_view(dump: &Value) -> &Value {
    &dump["shell"]["aside"]["goal"]
}

fn chip(dump: &Value) -> &Value {
    &dump["shell"]["controls"]["goal"]
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_string))
        .collect()
}

fn dividers(dump: &Value, id: &str) -> Vec<String> {
    session(dump, id)["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "goalIteration")
        .filter_map(|r| r["text"].as_str().map(str::to_string))
        .collect()
}

/// `n/max · phase · $spent · m:ss`, the chip's text.
fn chip_reads(text: &str, head: &str) -> bool {
    let parts: Vec<&str> = text.split(" · ").collect();
    text.starts_with(head)
        && parts.len() == 4
        && parts[2].starts_with('$')
        && parts[3].split(':').count() == 2
        && parts[3].split(':').all(|p| p.parse::<u32>().is_ok())
}

/// The text with its clock reading masked, so the golden holds still.
fn masked(text: &str) -> String {
    text.split(" · ")
        .map(|p| {
            match p.contains(':') || p.ends_with('s') && p.starts_with(|c: char| c.is_ascii_digit())
            {
                true => "$CLOCK",
                false => p,
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn start(j: &mut Journey, io: &Io, client: &RpcClient, ws: &str) -> Goal {
    let spec = GoalSpec {
        condition: "E2E_GOAL_ASIDE".into(),
        work_prompt: "Work toward the goal.".into(),
        source: GoalSource::Composer,
        source_ref: None,
        source_phase: None,
        checks: vec![GoalCheck::Command {
            command: "false".into(),
            timeout_secs: 60,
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
    j.alias(&goal.id, "$GOAL");
    j.alias(&goal.session_id, "$GOAL_SESSION");
    goal
}

fn wait_goal(
    io: &Io,
    client: &RpcClient,
    goal: &str,
    done: impl Fn(&GoalDetail) -> bool,
) -> Option<GoalDetail> {
    let deadline = Instant::now() + GOAL_WAIT;
    loop {
        let detail: Option<GoalDetail> =
            io.handle().block_on(client.get_goal(goal.to_string())).ok();
        if detail.as_ref().is_some_and(&done) {
            return detail;
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn open_session(shell: &mut Shell, id: &str) -> bool {
    let row = format!("sessions:{id}");
    if !painted(&shell.dump(), "sessions-popover") {
        shell.click("status-sessions");
    }
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

#[test]
fn gpui_goal_aside() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_goal_aside", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Goal aside"));
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");

    j.step("a goal runs two failing iterations and holds in its third");
    control(&sandbox, "hold", "3");
    let goal = start(&mut j, &io, &client, &ws);
    let held = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.status == GoalStatus::Running
            && d.goal.iteration == 3
            && d.iterations
                .iter()
                .filter(|it| it.ended_at.is_some())
                .count()
                == 2
    });
    j.guard(
        "the goal is running its third iteration, two behind it",
        held.is_some_and(|d| d.goal.iteration == 3 && d.goal.status == GoalStatus::Running),
        json!({}),
    );

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("focusing the running goal's session opens the aside on its Goal view");
    let opened = open_session(&mut shell, &goal.session_id);
    let (shown, d) = shell.wait(SETTLE, |d| {
        aside(d)["view"] == "goal" && painted(d, "goal-aside")
    });
    j.guard(
        "the aside shows, on the Goal segment beside Changes",
        opened
            && shown
            && aside(&d)["hidden"] == false
            && strings(&aside(&d)["segments"]) == ["goal", "changes"]
            && painted(&d, "aside-view:goal"),
        json!({ "view": aside(&d)["view"], "segments": aside(&d)["segments"], "hidden": aside(&d)["hidden"] }),
    );

    j.step("the Goal view's header, tiles and per-iteration timeline");
    let (listed, d) = shell.wait(SETTLE, |d| {
        goal_view(d)["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 3)
    });
    let g = goal_view(&d).clone();
    let rows = g["rows"].as_array().cloned().unwrap_or_default();
    j.guard(
        "Running · working, with Pause, Stop and Edit, the condition and Ad-hoc source",
        g["pill"] == "Running · working"
            && strings(&g["controls"])
                == ["goal-aside-pause", "goal-aside-stop", "goal-aside-edit"]
            && g["condition"] == "E2E_GOAL_ASIDE"
            && g["source"]
                .as_str()
                .is_some_and(|s| s.starts_with("Ad-hoc goal · started ")),
        json!({ "pill": g["pill"], "controls": g["controls"], "condition": g["condition"], "source": g["source"].as_str().map(|s| s.split(" · ").next().unwrap_or_default().to_string()) }),
    );
    j.guard(
        "the tiles read 3 / 5 iterations, the spend of $10.00 and the active time of 1:00:00",
        g["tiles"]["iterations"] == "3 / 5"
            && g["tiles"]["spend"]
                .as_str()
                .is_some_and(|s| s.starts_with('$') && s.ends_with(" / $10.00"))
            && g["tiles"]["time"]
                .as_str()
                .is_some_and(|s| s.ends_with(" / 1:00:00")),
        json!({ "iterations": g["tiles"]["iterations"] }),
    );
    j.guard(
        "one timeline row per iteration: two failed, the third working",
        listed
            && rows.iter().map(|r| r["n"].as_u64()).collect::<Vec<_>>()
                == [Some(1), Some(2), Some(3)]
            && rows[0]["outcome"] == "fail"
            && rows[1]["outcome"] == "fail"
            && rows[2]["outcome"] == "running"
            && rows[2]["text"] == "working…"
            && (1..=3).all(|n| painted(&d, &format!("goal-timeline-row:{n}"))),
        json!({ "rows": rows.iter().map(|r| json!({ "n": r["n"], "outcome": r["outcome"] })).collect::<Vec<_>>() }),
    );
    j.guard(
        "the newest checked iteration's checks list the failed command",
        g["shown"] == 2
            && strings(&g["checks"]["failed"]) == ["false"]
            && g["checks"]["passed"] == 0,
        json!({ "shown": g["shown"], "checks": g["checks"] }),
    );

    j.step("each iteration's prompt is a divider with its count, time and spend");
    let (labelled, d) = shell.wait(SETTLE, |d| dividers(d, &goal.session_id).len() == 3);
    let labels = dividers(&d, &goal.session_id);
    j.guard(
        "Iteration N of 5, with the elapsed time and spend once it ended",
        labelled
            && labels[0].starts_with("Iteration 1 of 5 · ")
            && labels[0].ends_with(" · $0.40")
            && labels[1].starts_with("Iteration 2 of 5 · ")
            && labels[2] == "Iteration 3 of 5",
        json!({ "labels": labels.iter().map(|l| masked(l)).collect::<Vec<_>>() }),
    );

    j.step("each checked iteration closes with a check strip");
    let strips = session(&d, &goal.session_id)["goalStrips"].clone();
    j.guard(
        "Checks · iteration 1 and 2, each 1 failed, with Details",
        strips
            .as_array()
            .is_some_and(|s| s.iter().map(|x| x["n"].as_u64()).eq([Some(1), Some(2)]))
            && strips[0]["text"] == "1 failed"
            && painted(&d, "goal-check-strip:1")
            && painted(&d, "goal-check-strip:2:details"),
        json!({ "strips": strips.as_array().into_iter().flatten().map(|x| json!({ "n": x["n"], "text": x["text"] })).collect::<Vec<_>>() }),
    );

    j.step("the segments switch the aside between Goal and Changes");
    let to_changes = shell.click("aside-view:changes");
    let (on_changes, _) = shell.wait(SETTLE, |d| {
        aside(d)["view"] == "changes" && !painted(d, "goal-aside")
    });
    let to_goal = shell.click("aside-view:goal");
    let (on_goal, _) = shell.wait(SETTLE, |d| {
        aside(d)["view"] == "goal" && painted(d, "goal-aside")
    });
    j.guard(
        "Changes, then Goal again",
        to_changes && on_changes && to_goal && on_goal,
        json!({}),
    );

    j.step("a strip's Details opens the Goal view on that iteration");
    shell.click("aside-view:changes");
    shell.wait(SETTLE, |d| aside(d)["view"] == "changes");
    let pressed = shell.click("goal-check-strip:1:details");
    let (picked, d) = shell.wait(SETTLE, |d| {
        aside(d)["view"] == "goal" && goal_view(d)["shown"] == 1
    });
    j.guard(
        "the aside is on Goal, listing iteration 1's checks",
        pressed && picked && painted(&d, "goal-aside"),
        json!({ "view": aside(&d)["view"], "shown": goal_view(&d)["shown"] }),
    );
    let pressed = shell.click("goal-timeline-row:2");
    let (repicked, _) = shell.wait(SETTLE, |d| goal_view(d)["shown"] == 2);
    j.guard(
        "a timeline row picks its iteration's checks",
        pressed && repicked,
        json!({}),
    );

    j.step("the status bar's goal chip reads the goal and ticks");
    let (read, d) = shell.wait(SETTLE, |d| {
        chip(d)["text"]
            .as_str()
            .is_some_and(|t| chip_reads(t, "3/5 · working · "))
    });
    let first = chip(&d)["text"].clone();
    let (ticked, d) = shell.wait(SETTLE, |d| {
        chip(d)["text"]
            .as_str()
            .is_some_and(|t| chip_reads(t, "3/5 · working · ") && first != t)
    });
    j.guard(
        "3/5 · working · $spent · m:ss, its time advancing",
        read && ticked && painted(&d, "goal-chip"),
        json!({ "text": first.as_str().map(masked), "ticked": ticked }),
    );
    let pressed = shell.click("goal-chip");
    let (popped, d) = shell.wait(SETTLE, |d| painted(d, "goal-chip:popover"));
    let p = chip(&d)["popover"].clone();
    let closed =
        shell.click("goal-chip") && shell.wait(SETTLE, |d| !painted(d, "goal-chip:popover")).0;
    j.guard(
        "its popover: Goal · running, the condition, step, meters and controls; the chip closes it",
        pressed
            && popped
            && p["title"] == "Goal · running"
            && p["condition"] == "E2E_GOAL_ASIDE"
            && p["step"] == "working"
            && p["meters"]
                .as_array()
                .is_some_and(|m| m.iter().map(|x| x["label"].clone()).eq([json!("iter"), json!("$"), json!("time")]))
            && p["meters"][0]["value"] == "3 / 5"
            && strings(&p["buttons"]) == ["goal-chip-pause", "goal-chip-stop", "goal-chip-edit"]
            && closed,
        json!({
            "title": p["title"],
            "condition": p["condition"],
            "step": p["step"],
            "meters": p["meters"].as_array().into_iter().flatten().map(|m| m["label"].clone()).collect::<Vec<_>>(),
            "iterations": p["meters"][0]["value"],
            "buttons": p["buttons"],
        }),
    );

    j.step("the aside's Pause, Resume and Stop drive the goal");
    let pressed = shell.click("goal-aside-pause");
    // The held turn ends only once the pause has landed, or the goal would run on.
    let pausing = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.step == Some(GoalStep::Pausing) || d.goal.status == GoalStatus::Paused
    });
    control(&sandbox, "hold", "4");
    control(&sandbox, "release", "");
    let paused = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.status == GoalStatus::Paused
    });
    let (shown, d) = shell.wait(SETTLE, |d| goal_view(d)["pill"] == "Paused");
    j.guard(
        "Pause pauses it: the pill reads Paused, offering Resume, Stop and Edit",
        pressed
            && pausing.is_some()
            && paused.is_some_and(|d| d.goal.status == GoalStatus::Paused)
            && shown
            && strings(&goal_view(&d)["controls"])
                == ["goal-aside-resume", "goal-aside-stop", "goal-aside-edit"],
        json!({ "pill": goal_view(&d)["pill"], "controls": goal_view(&d)["controls"] }),
    );
    let pressed = shell.click("goal-aside-resume");
    let resumed = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.status == GoalStatus::Running && d.goal.iteration == 4
    });
    let (shown, d) = shell.wait(SETTLE, |d| {
        goal_view(d)["pill"]
            .as_str()
            .is_some_and(|p| p.starts_with("Running"))
            && goal_view(d)["tiles"]["iterations"] == "4 / 5"
    });
    j.guard(
        "Resume runs its fourth iteration",
        pressed && resumed.is_some() && shown,
        json!({ "iterations": goal_view(&d)["tiles"]["iterations"] }),
    );
    let pressed = shell.click("goal-aside-stop");
    let stopping = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.step == Some(GoalStep::Stopping) || d.goal.status == GoalStatus::Stopped
    });
    control(&sandbox, "release", "");
    let stopped = wait_goal(&io, &client, &goal.id, |d| {
        d.goal.status == GoalStatus::Stopped
    });
    let (shown, d) = shell.wait(SETTLE, |d| {
        goal_view(d)["pill"] == "Stopped"
            && chip(d)["text"]
                .as_str()
                .is_some_and(|t| chip_reads(t, "4/5 · stopped · "))
    });
    j.guard(
        "Stop stops it: the pill reads Stopped with Start again, and the chip follows",
        pressed
            && stopping.is_some()
            && stopped.is_some_and(|d| d.goal.status == GoalStatus::Stopped)
            && shown
            && strings(&goal_view(&d)["controls"]) == ["goal-aside-start-again"],
        json!({ "pill": goal_view(&d)["pill"], "controls": goal_view(&d)["controls"], "chip": chip(&d)["text"].as_str().map(|t| t.split(" · ").take(2).collect::<Vec<_>>().join(" · ")) }),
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
