//! Plan builds that start real work: Approve & build, Approve & build until met and the goal
//! sheet's submit, against `goal_stub`'s claude. Needs `--features gpui`.

use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{GoalSource, GoalStatus, GoalStep};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{PLAN_SESSION_TITLE, Shell, mac, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, clear, control, control_for};
use hyprlayer_e2e::plans::{PLAN, plan_session, shared_thoughts};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const MODELS: &str = r#"[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)","supportedEffortLevels":["medium","high"]}]"#;
const START: Duration = Duration::from_secs(60);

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

/// The session tabs' (title, key), but for the ones the scenario opened to reach a plan.
fn session_tabs(dump: &Value) -> Vec<(String, String)> {
    tabs(dump)
        .into_iter()
        .filter(|t| t["kind"] == "session" && t["key"].is_string())
        .filter(|t| t["title"] != PLAN_SESSION_TITLE)
        .map(|t| {
            (
                t["title"].as_str().unwrap_or_default().to_string(),
                t["key"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn status(path: &Path) -> String {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    hyprlayer_desktop::plan_doc::parse(&content, "")
        .status
        .unwrap_or_default()
}

/// Polls `read` until it answers or `within` passes.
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

fn write_plan(dir: &Path, name: &str) -> String {
    let path = dir.join("plans").join(name);
    std::fs::create_dir_all(path.parent().expect("a plans dir")).expect("create the plans dir");
    let plan = PLAN.replace("status: active", "status: draft");
    let plan = match cfg!(windows) {
        true => plan
            .replace(
                "`test \"$(cat counter.txt)\" -ge 3`",
                "`if ([int](Get-Content -Raw counter.txt) -lt 3) { exit 1 }`",
            )
            .replace(
                "`test -d .`",
                "`if (-not (Test-Path -PathType Container .)) { exit 1 }`",
            ),
        false => plan,
    };
    std::fs::write(&path, plan).expect("write a plan");
    path.display().to_string()
}

fn attach(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, path: &str) {
    io.handle()
        .block_on(j.call(
            client,
            Request::AttachWorkstreamDoc {
                id: ws.to_string(),
                doc_path: path.to_string(),
                role: "plan".into(),
            },
        ))
        .expect("attach_workstream_doc");
}

fn select_all() -> &'static str {
    if mac() { "cmd-a" } else { "ctrl-a" }
}

fn working(io: &Io, client: &RpcClient, session: &str) -> bool {
    io.handle()
        .block_on(client.list_active_sessions())
        .unwrap_or_default()
        .iter()
        .any(|a| a.session.id == session && a.session.working)
}

/// Starts a `stage` session whose first turn stays mid-turn (`slow`) until it is killed; its id,
/// once the server reports it working.
fn start_working(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    sandbox: &Sandbox,
    ws: &str,
    stage: Stage,
    alias: &str,
) -> Option<String> {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            stage,
            "Keep at it".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    j.alias(&session.id, alias);
    control_for(sandbox, &session.id, "slow", "");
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
    poll(START, || working(io, client, &session.id).then_some(()))?;
    Some(session.id)
}

fn shown_tab(dump: &Value) -> Value {
    let panes = dump["shell"]["tabs"]["panes"].as_array();
    panes
        .and_then(|panes| panes.first())
        .and_then(|pane| {
            let tabs = pane["tabs"].as_array()?;
            tabs.iter().find(|t| t["id"] == pane["active"])
        })
        .cloned()
        .unwrap_or_default()
}

fn draft(dump: &Value) -> Value {
    shown_tab(dump)["view"]["composer"]["text"].clone()
}

fn goal_form(shell: &mut Shell) -> bool {
    shell.click("composer:goal") && shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true).0
}

/// Opens a workstream from the sidebar, then its plan in the aside, through the session naming it.
fn open_plan(shell: &mut Shell, ws: &str, anchor: &str) -> (bool, Value) {
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.show_plan(ws, anchor);
    shell.wait(SETTLE, |d| {
        let v = view(d, "plan");
        v["mode"] == "draft" && v["approve"] == json!({ "shown": true, "blocked": null })
    })
}

#[test]
fn gpui_goal_start() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_goal_start", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[("README.md", "# demo\n"), ("app/marker.txt", "here\n")],
    );
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let first = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Build once"));
    let ws_a = text(&first, "/item/id");
    j.alias(&ws_a, "$WS_A");
    let second = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Build until met",
    ));
    let ws_b = text(&second, "/item/id");
    j.alias(&ws_b, "$WS_B");
    let third = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "From a draft"));
    let ws_c = text(&third, "/item/id");
    j.alias(&ws_c, "$WS_C");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan_a = write_plan(&shared, "counter-a.md");
    let plan_b = write_plan(&shared, "counter-b.md");
    attach(&io, &mut j, &client, &ws_a, &plan_a);
    attach(&io, &mut j, &client, &ws_b, &plan_b);
    let (anchor_a, anchor_b) = io.handle().block_on(async {
        let a = plan_session(&mut j, &client, &ws_a, &plan_a, "$PLAN_SESSION_A").await;
        let b = plan_session(&mut j, &client, &ws_b, &plan_b, "$PLAN_SESSION_B").await;
        (a, b)
    });
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    // Each workstream is listed first, since a tab opens on the row the sidebar knows.
    shell.wait(SETTLE, |d| painted(d, &format!("workstreams:{ws_a}")));
    shell.wait(SETTLE, |d| painted(d, &format!("workstreams:{ws_b}")));

    j.step("only a plan-stage session mid-turn holds the plan's approval");
    let (ready, _) = open_plan(&mut shell, &ws_a, &anchor_a);
    let chat = start_working(
        &io,
        &mut j,
        &client,
        &sandbox,
        &ws_a,
        Stage::General,
        "$BUSY_CHAT",
    );
    let writer = start_working(
        &io,
        &mut j,
        &client,
        &sandbox,
        &ws_a,
        Stage::Plan,
        "$PLAN_WRITER",
    );
    let (held, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["approve"]["blocked"] == "Still writing…"
    });
    let blocked = view(&d, "plan")["approve"].clone();
    let killed = writer.as_ref().is_some_and(|id| {
        io.handle()
            .block_on(client.kill_session(id.clone()))
            .is_ok()
    });
    let (freed, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["approve"] == json!({ "shown": true, "blocked": null })
    });
    let chat_working = chat.as_ref().is_some_and(|id| working(&io, &client, id));
    j.guard(
        "the plan writer's turn blocks Approve & build as still writing; a chat's turn does not",
        ready && held && killed && freed && chat_working,
        json!({
            "whileWriting": blocked,
            "afterWriter": view(&d, "plan")["approve"],
            "chatWorking": chat_working,
        }),
    );

    j.step("Approve & build starts the implement session with the plan, then marks it active");
    shell.click("plan-approve");
    let (opened, d) = shell.wait(START, |d| !session_tabs(d).is_empty());
    let (title, session) = session_tabs(&d).into_iter().next().unwrap_or_default();
    j.alias(&session, "$APPROVED_SESSION");
    let active = io
        .handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions");
    let started = active.iter().find(|a| a.session.id == session);
    j.guard(
        "a session tab opens on an implement session in this workstream",
        ready
            && opened
            && title == "Implement"
            && started
                .is_some_and(|a| a.session.stage == Stage::Implement && a.workstream.id == ws_a),
        json!({
            "title": title,
            "stage": started.map(|a| a.session.stage.as_str()),
            "inFirstWorkstream": started.map(|a| a.workstream.id == ws_a),
        }),
    );
    let lines = poll(START, || {
        Some(user_lines(&sandbox, &session)).filter(|l| !l.is_empty())
    })
    .unwrap_or_default();
    j.guard(
        "its first turn names the plan",
        lines.first().is_some_and(|l| l.contains(&plan_a)),
        json!({ "turns": lines.len(), "namesPlan": lines.first().is_some_and(|l| l.contains(&plan_a)) }),
    );
    let (tracking, d) = shell.wait(SETTLE, |d| view(d, "plan")["mode"] == "tracking");
    j.guard(
        "the plan's status is active on disk, and the Plan panel tracks it",
        status(Path::new(&plan_a)) == "active" && tracking,
        json!({ "status": status(Path::new(&plan_a)), "mode": view(&d, "plan")["mode"] }),
    );

    j.step("Approve & build until met starts a goal from the second plan");
    // From here every turn waits for a release, so the goals stay running and only the
    // released turn ends.
    control(&sandbox, "hold", "");
    let (ready, _) = open_plan(&mut shell, &ws_b, &anchor_b);
    shell.click("plan-build-mode:until");
    let (derived, _) = shell.wait(SETTLE, |d| {
        view(d, "plan")["until"]["commands"]
            .as_array()
            .is_some_and(|c| c.len() == 5)
    });
    shell.click("plan-approve-until");
    let (opened, d) = shell.wait(START, |d| !session_tabs(d).is_empty());
    let goals = io
        .handle()
        .block_on(client.list_goals(Some(ws_b.clone()), true))
        .expect("list_goals");
    let goal = goals.first();
    if let Some(goal) = goal {
        j.alias(&goal.id, "$UNTIL_GOAL");
        j.alias(&goal.session_id, "$UNTIL_SESSION");
    }
    let tab = session_tabs(&d).into_iter().next().unwrap_or_default();
    j.guard(
        "one running goal from the plan, and a tab on its session",
        ready
            && derived
            && opened
            && goals.len() == 1
            && goal.is_some_and(|g| {
                g.status == GoalStatus::Running
                    && g.source == GoalSource::Plan
                    && g.source_ref.as_deref() == Some(plan_b.as_str())
                    && g.session_id == tab.1
            })
            && tab.0 == "Implement",
        json!({
            "goals": goals.len(),
            "status": goal.map(|g| g.status.as_str()),
            "source": goal.map(|g| g.source.as_str()),
            "sourceRef": goal.and_then(|g| g.source_ref.as_deref()).map(|p| p == plan_b),
            "tab": tab.0,
        }),
    );
    // The count reads 1 once the held first iteration is sent.
    let (live, d) = shell.wait(SETTLE, |d| view(d, "plan")["goalAction"] == "Goal 1/10");
    j.guard(
        "the plan is active, and its header now shows the live goal",
        status(Path::new(&plan_b)) == "active"
            && live
            && view(&d, "plan")["goalAction"] == "Goal 1/10",
        json!({ "status": status(Path::new(&plan_b)), "goalAction": view(&d, "plan")["goalAction"] }),
    );

    j.step("a finished iteration's command outcomes show on the plan's checks");
    // One release lets the goal's held first iteration end; its second then holds.
    let until_goal = goal.map(|g| g.id.clone()).unwrap_or_default();
    control(&sandbox, "release", "");
    let checked = poll(START, || {
        let detail = io
            .handle()
            .block_on(client.get_goal(until_goal.clone()))
            .ok()?;
        detail
            .iterations
            .iter()
            .any(|i| !i.results.is_empty())
            .then_some(())
    });
    let outcome = |d: &Value, phase: usize, row: usize| {
        view(d, "plan")["phases"][phase]["rows"][row]["outcome"].clone()
    };
    let (shown, d) = shell.wait(SETTLE, |d| {
        outcome(d, 0, 0) == "fail" && outcome(d, 1, 1) == "pass"
    });
    j.guard(
        "the counter's command failed and the root's passed, beside their boxes; prose and manual checks show none",
        checked.is_some() && shown && outcome(&d, 1, 0).is_null() && outcome(&d, 1, 2).is_null(),
        json!({
            "counter": outcome(&d, 0, 0),
            "root": outcome(&d, 1, 1),
            "prose": outcome(&d, 1, 0),
            "manual": outcome(&d, 1, 2),
        }),
    );

    j.step("the goal sheet's submit starts a goal and closes its tab");
    let row = format!("workstreams:{ws_a}");
    shell.click(&row);
    shell.show_plan(&ws_a, &anchor_a);
    shell.wait(SETTLE, |d| {
        view(d, "plan")["goalAction"] == "Run plan until met"
    });
    shell.click("plan-goal-action");
    let (sheet, d) = shell.wait(SETTLE, |d| {
        view(d, "goal")["ready"] == true && view(d, "goal")["blocked"].is_null()
    });
    let g = view(&d, "goal");
    j.guard(
        "the sheet opens on the whole plan's goal, ready to start in a new session",
        sheet && g["runIn"]["mode"] == "new" && g["runIn"]["harness"] == "claude",
        json!({ "page": g["page"], "checksOn": g["checksOn"], "runIn": g["runIn"] }),
    );
    shell.click("goal-submit");
    let (closed, d) = shell.wait(START, |d| {
        view(d, "goal").is_null() && session_tabs(d).len() == 2
    });
    let goals = io
        .handle()
        .block_on(client.list_goals(Some(ws_a.clone()), true))
        .expect("list_goals");
    let goal = goals.first();
    if let Some(goal) = goal {
        j.alias(&goal.id, "$SHEET_GOAL");
        j.alias(&goal.session_id, "$SHEET_SESSION");
    }
    j.guard(
        "the goal runs from the plan in its own session, whose tab opens as the sheet closes",
        closed
            && goals.len() == 1
            && goal.is_some_and(|g| {
                g.status == GoalStatus::Running
                    && g.source_ref.as_deref() == Some(plan_a.as_str())
                    && session_tabs(&d).iter().any(|(_, key)| *key == g.session_id)
            }),
        json!({
            "goals": goals.len(),
            "status": goal.map(|g| g.status.as_str()),
            "tabs": session_tabs(&d).iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(),
        }),
    );

    j.step(
        "the status bar's goal chip shows the running goal, and its popover pauses and stops it",
    );
    let sheet_goal = goal.map(|g| g.id.clone()).unwrap_or_default();
    let sheet_session = goal.map(|g| g.session_id.clone()).unwrap_or_default();
    let focused = tab_ids(&shell.dump(), |t| t["key"] == sheet_session.as_str())
        .first()
        .is_some_and(|tab| shell.click(tab));
    let (chipped, d) = shell.wait(SETTLE, |d| painted(d, "goal-chip"));
    let size = shell.bounds().size;
    shell.resize(1400., f32::from(size.height));
    shell.wait(SETTLE, |d| painted(d, "goal-chip"));
    let bar = ["status:effort", "goal-chip", "scripts-button"].map(|id| shell.bounds_of(id));
    shell.resize(f32::from(size.width), f32::from(size.height));
    let fits = bar.windows(2).all(|w| {
        w[0].zip(w[1])
            .is_some_and(|(a, b)| a.right() <= b.left() + gpui::px(1.))
    });
    let chip = d["shell"]["controls"]["goal"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let parts: Vec<&str> = chip.split(" · ").collect();
    let chip_shape = parts.len() == 4
        && parts[0].ends_with("/10")
        && parts[2].starts_with('$')
        && parts[3].contains(':');
    let opened = shell.click("goal-chip")
        && shell
            .wait(SETTLE, |d| {
                [
                    "goal-chip:popover",
                    "goal-chip-pause",
                    "goal-chip-stop",
                    "goal-chip-edit",
                ]
                .iter()
                .all(|id| painted(d, id))
            })
            .0;
    let read = |io: &Io| {
        io.handle()
            .block_on(client.get_goal(sheet_goal.clone()))
            .ok()
            .map(|d| d.goal)
    };
    // A held turn defers the pause to its end, so the goal reads pausing until then.
    let paused = shell.click("goal-chip-pause")
        && poll(SETTLE, || {
            read(&io)
                .filter(|g| g.status == GoalStatus::Paused || g.step == Some(GoalStep::Pausing))
        })
        .is_some();
    let stop_shown = shell.wait(SETTLE, |d| painted(d, "goal-chip-stop")).0
        || (shell.click("goal-chip") && shell.wait(SETTLE, |d| painted(d, "goal-chip-stop")).0);
    let stopped = stop_shown
        && shell.click("goal-chip-stop")
        && poll(START, || {
            read(&io).filter(|g| g.status == GoalStatus::Stopped)
        })
        .is_some();
    let (ended, _) = shell.wait(SETTLE, |d| {
        d["shell"]["controls"]["goal"]["text"]
            .as_str()
            .is_some_and(|t| t.contains(" · stopped · "))
    });
    j.guard(
        "the chip reads iteration/limit · phase · spend · time, Pause and Stop reach the server, and the chip follows",
        focused && chipped && chip_shape && opened && paused && stopped && ended,
        json!({
            "chipParts": parts.len(),
            "opened": opened,
            "paused": paused,
            "stopped": stopped,
            "stoppedChip": ended,
        }),
    );
    j.guard(
        "the chip's label truncates, so effort, the chip and the scripts button sit side by side",
        fits,
        json!({ "fits": fits }),
    );

    j.step("Save on an edit sheet beside only its goal's session tab saves and closes the sheet");
    let until_session = io
        .handle()
        .block_on(client.get_goal(until_goal.clone()))
        .map(|d| d.goal.session_id)
        .unwrap_or_default();
    let row = format!("workstreams:{ws_b}");
    shell.click(&row);
    shell.show_plan(&ws_b, &anchor_b);
    shell.wait(SETTLE, |d| {
        view(d, "plan")["goalAction"]
            .as_str()
            .is_some_and(|a| a.starts_with("Goal "))
    });
    shell.click("plan-goal-action");
    let (sheet, _) = shell.wait(SETTLE, |d| {
        view(d, "goal")["mode"] == "edit" && view(d, "goal")["ready"] == true
    });
    // Closing the goal's own session tab would end the session, and the goal with it.
    let kept = |t: &Value| t["kind"] == "goal" || t["key"] == until_session.as_str();
    let pressed = tab_ids(&shell.dump(), |t| !kept(t))
        .iter()
        .all(|tab| shell.click(tab) && shell.chord("tab.close").1);
    let (pair, _) = shell.wait(SETTLE, |d| {
        tabs(d).len() == 2 && tabs(d).into_iter().all(kept)
    });
    let sheet_tab = tab_ids(&shell.dump(), |t| t["kind"] == "goal");
    let shown = sheet_tab.first().is_some_and(|tab| shell.click(tab));
    shell.click("goal-nav:goal");
    shell.click("goal-condition");
    shell.key(select_all());
    shell.key("backspace");
    shell.type_text("The counter reaches three");
    let (typed, _) = shell.wait(SETTLE, |d| {
        view(d, "goal")["fields"]["condition"] == "The counter reaches three"
    });
    shell.click("goal-submit");
    let (closed, d) = shell.wait(START, |d| view(d, "goal").is_null());
    let left: Vec<Value> = tabs(&d)
        .iter()
        .map(|t| json!([t["kind"], t["key"], t["title"]]))
        .collect();
    let condition = io
        .handle()
        .block_on(client.get_goal(until_goal.clone()))
        .map(|d| d.goal.condition)
        .unwrap_or_default();
    j.guard(
        "the edit sheet saves the condition and closes, leaving the goal's session tab",
        sheet
            && pressed
            && pair
            && shown
            && typed
            && closed
            && condition == "The counter reaches three"
            && left.len() == 1
            && left[0][0] == "session"
            && left[0][1] == until_session.as_str(),
        json!({ "tabs": left, "condition": condition }),
    );

    j.step("closing the goal's session tab ends the session, and the goal with it");
    // The last tab never closes, as `isLastTab` keeps it.
    let added = shell.chord("tab.new").1;
    let closed = added
        && tab_ids(&shell.dump(), |t| t["key"] == until_session.as_str())
            .first()
            .is_some_and(|tab| shell.click(tab) && shell.chord("tab.close").1);
    let deadline = Instant::now() + START;
    let ended = loop {
        let detail = io
            .handle()
            .block_on(client.get_goal(until_goal.clone()))
            .ok();
        let goal = detail.map(|d| d.goal);
        if goal.as_ref().is_some_and(|g| g.end_reason.is_some()) || Instant::now() >= deadline {
            break goal;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let live = poll(Duration::from_secs(10), || {
        io.handle()
            .block_on(client.list_active_sessions())
            .ok()
            .filter(|active| !active.iter().any(|a| a.session.id == until_session))
    })
    .is_none();
    let reason = ended
        .as_ref()
        .and_then(|g| g.end_reason)
        .map(|r| r.as_str());
    j.guard(
        "the server no longer runs the session, and the goal ended as session_ended",
        closed && !live && reason == Some("session_ended"),
        json!({
            "status": ended.as_ref().map(|g| g.status.as_str()),
            "endReason": reason,
            "live": live,
        }),
    );

    j.step("a goal cancelled from a draft leaves the draft, its file and its cursor in the message box");
    let row = format!("workstreams:{ws_c}");
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "composer:goal"));
    let from = shown_tab(&shell.dump());
    let added = shell.chord("tab.new").1;
    let back = from["id"]
        .as_u64()
        .is_some_and(|id| shell.show_tab(id as u32));
    shell.wait(SETTLE, |d| shown_tab(d)["id"] == from["id"]);
    shell.type_text("Count to three");
    let file = sandbox.root.join("notes.txt");
    std::fs::write(&file, "notes").expect("write a file to attach");
    let attached = shell.click("composer:attach")
        && shell
            .wait(SETTLE, |d| painted(d, "composer:attach:files"))
            .0
        && shell.click("composer:attach:files");
    shell.pick_paths(vec![file]);
    let files = |d: &Value| {
        shown_tab(d)["view"]["composer"]["attachments"]
            .as_array()
            .map_or(0, Vec::len)
    };
    shell.wait(SETTLE, |d| files(d) == 1);
    let opened = goal_form(&mut shell);
    shell.click("goal-cancel");
    let (cancelled, d) = shell.wait(SETTLE, |d| {
        view(d, "goal").is_null() && shown_tab(d)["id"] == from["id"]
    });
    let kept = (draft(&d), files(&d));
    shell.type_text("!");
    let typed = draft(&shell.dump());
    j.guard(
        "Cancel goes back to the tab the goal came from, with its text and file, and typing goes on at the end",
        added && back && attached && opened && cancelled
            && kept == (json!("Count to three"), 1)
            && typed == "Count to three!",
        json!({ "cancelled": cancelled, "text": kept.0, "files": kept.1, "typedOn": typed }),
    );

    j.step("the goal form takes the keyboard as it opens, and keeps what is typed before it has loaded");
    let condition = |d: &Value| view(d, "goal")["fields"]["condition"].clone();
    shell.link().stalled.store(true, Relaxed);
    let pressed = shell.click("composer:goal");
    let (loading, _) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == false);
    shell.type_text(" Then");
    shell.link().stalled.store(false, Relaxed);
    shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    shell.type_text(" stop");
    let (kept, d) = shell.wait(SETTLE, |d| condition(d) == "Count to three! Then stop");
    let typed = condition(&d);
    shell.click("goal-cancel");
    let (handed, d) = shell.wait(SETTLE, |d| draft(d) == "Count to three! Then stop");
    j.guard(
        "every key lands after the message's text, and Cancel gives it all back once",
        pressed && loading && kept && handed,
        json!({ "condition": typed, "text": draft(&d) }),
    );

    j.step("text typed in the goal form goes to the message box when its tab closes");
    let opened = goal_form(&mut shell);
    shell.click("goal-condition");
    shell.key(select_all());
    shell.key("backspace");
    shell.type_text("Count to four");
    shell.wait(SETTLE, |d| {
        view(d, "goal")["fields"]["condition"] == "Count to four"
    });
    shell.key("escape");
    let escaped = view(&shell.dump(), "goal")["fields"]["condition"].clone();
    let away = from["id"]
        .as_u64()
        .is_some_and(|id| shell.show_tab(id as u32));
    let form = tab_ids(&shell.dump(), |t| t["kind"] == "goal");
    let returned = form.first().is_some_and(|tab| shell.click(tab));
    let switched = view(&shell.dump(), "goal")["fields"]["condition"].clone();
    let closed = shell.chord("tab.close").1;
    shell.wait(SETTLE, |d| view(d, "goal").is_null());
    shell.show_tab(from["id"].as_u64().unwrap_or_default() as u32);
    let (handed, d) = shell.wait(SETTLE, |d| draft(d) == "Count to four");
    j.guard(
        "Escape and another tab leave the form as it was, and closing it puts its text in the message box",
        opened && away && returned && closed && handed
            && escaped == "Count to four"
            && switched == "Count to four",
        json!({ "afterEscape": escaped, "afterSwitch": switched, "text": draft(&d) }),
    );

    j.step("a goal that starts takes its draft with it");
    let opened = goal_form(&mut shell);
    shell.click("goal-submit");
    let (started, _) = shell.wait(START, |d| {
        view(d, "goal").is_null() && !session_tabs(d).is_empty()
    });
    let goals = io
        .handle()
        .block_on(client.list_goals(Some(ws_c.clone()), true))
        .expect("list_goals");
    if let Some(goal) = goals.first() {
        j.alias(&goal.id, "$DRAFT_GOAL");
        j.alias(&goal.session_id, "$DRAFT_SESSION");
    }
    shell.show_tab(from["id"].as_u64().unwrap_or_default() as u32);
    let (spent, d) = shell.wait(SETTLE, |d| draft(d) == "");
    let conditions: Vec<&str> = goals.iter().map(|g| g.condition.as_str()).collect();
    j.guard(
        "one goal runs from the text, and the message box it came from is empty",
        opened && started && spent && conditions == ["Count to four"],
        json!({ "conditions": conditions, "text": draft(&d) }),
    );

    j.step("the goals stop and the sessions end");
    let failures = io.handle().block_on(async {
        let mut failures = Vec::new();
        for ws in [&ws_a, &ws_b, &ws_c] {
            for goal in client
                .list_goals(Some(ws.clone()), true)
                .await
                .unwrap_or_default()
            {
                if let Err(e) = client.stop_goal(goal.id).await {
                    failures.push(format!("stop_goal: {}", e.code));
                }
            }
        }
        for active in client.list_active_sessions().await.unwrap_or_default() {
            if [&ws_a, &ws_b, &ws_c].contains(&&active.workstream.id)
                && let Err(e) = client.kill_session(active.session.id).await
            {
                failures.push(format!("kill_session: {}", e.code));
            }
        }
        failures
    });
    clear(&sandbox, "hold");
    j.guard(
        "every goal stopped and every session ended",
        failures.is_empty(),
        json!({ "failures": failures }),
    );

    j.step("after a start the status bar never names a model Claude Code did not");
    let fresh = (io.handle()).block_on(create_workstream(&mut j, &client, &project, "Fresh chat"));
    let fresh = text(&fresh, "/item/id");
    j.alias(&fresh, "$WS_FRESH");
    control(&sandbox, "models", MODELS);
    control(&sandbox, "slow-boot", "500");
    let mut named = Vec::new();
    for _ in 0..3 {
        shell = shell.reopen(&io, &sandbox);
        let row = format!("workstreams:{fresh}");
        shell.wait(SETTLE, |d| painted(d, &project_row));
        if !painted(&shell.dump(), &row) {
            shell.click(&project_row);
        }
        shell.wait(SETTLE, |d| painted(d, &row));
        shell.click(&row);
        let mut seen: Vec<String> = Vec::new();
        let mut places = std::collections::BTreeSet::new();
        for _ in 0..500 {
            let d = shell.dump();
            let name = match painted(&d, "status:model") {
                true => text(&d, "/shell/controls/model/label"),
                false => String::new(),
            };
            if !name.is_empty() && seen.last() != Some(&name) {
                seen.push(name);
            }
            if let Some(at) = shell.bounds_of("status:permission") {
                places.insert(f32::from(at.left()).round() as i32);
            }
            if seen.last().is_some_and(|name| name == "Opus 5.5") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            shell.advance_clock(Duration::from_millis(10));
        }
        named.push((seen, places.len()));
    }
    clear(&sandbox, "models");
    clear(&sandbox, "slow-boot");
    j.guard(
        "the first name shown is the right one and nothing beside it moves, on each of three starts",
        (named.iter()).all(|(seen, places)| seen == &["Opus 5.5"] && *places == 1),
        json!({ "named": named }),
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
