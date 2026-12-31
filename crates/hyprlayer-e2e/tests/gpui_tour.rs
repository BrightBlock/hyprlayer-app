//! First run through the GPUI shell: Help starts it, each of the nine walkthrough steps finds its control,
//! the Lead step sends a real message, and Esc, Resume, Start over and Skip tour keep or end its place.
//! Needs `--features gpui`.

use std::time::Duration;

use gpui::{AppContext as _, Focusable as _};
use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_desktop::features::tour::steps::{SAFE_FIRST_TASK, by_id};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{McpDriver, env_var, set_level, tool_text, wait_agent_env};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);

fn tour(d: &Value) -> &Value {
    &d["tour"]
}

fn at(d: &Value, step: &str) -> bool {
    tour(d)["active"]["step"] == json!(step)
}

fn active(d: &Value) -> Value {
    let a = &tour(d)["active"];
    json!({ "step": a["step"], "index": a["index"], "total": a["total"] })
}

fn outlines(shell: &mut Shell, id: &str) -> bool {
    let window = shell.window;
    let info = shell
        .cx
        .update_window(window.into(), |_, window, _| {
            (
                window.viewport_size(),
                f32::from(window.rem_size()) / hyprlayer_ui::scale::BASE_REM,
            )
        })
        .ok();
    let (anchor, highlight) = shell.cx.read(|cx| {
        (
            hyprlayer_ui::track::Anchors::find_rect(cx, id),
            Tracker::find(cx, "tour-highlight"),
        )
    });
    let near = |x: gpui::Pixels, y: gpui::Pixels| (f32::from(x) - f32::from(y)).abs() < 1.0;
    match (anchor, highlight, info) {
        (Some(a), Some(h), Some((view, zoom))) => {
            let Some(want) = hyprlayer_desktop::features::tour::place::ring_bounds(
                a.visible, a.clip, view, zoom,
            ) else {
                return false;
            };
            near(h.origin.x, want.origin.x)
                && near(h.origin.y, want.origin.y)
                && near(h.size.width, want.size.width)
                && near(h.size.height, want.size.height)
        }
        _ => false,
    }
}

/// The also chip's dashed outline sits on the tracked control `id`.
fn also_at(shell: &mut Shell, d: &Value, id: &str) -> bool {
    let want = shell.cx.read(|cx| Tracker::find(cx, id));
    let got: Vec<f64> = (tour(d)["view"]["also"].as_array().into_iter().flatten())
        .filter_map(Value::as_f64)
        .collect();
    want.is_some_and(|w| {
        let w =
            [w.origin.x, w.origin.y, w.size.width, w.size.height].map(|v| f64::from(f32::from(v)));
        got.len() == 4 && w.iter().zip(&got).all(|(w, g)| (w - g).abs() < 0.5)
    })
}

/// The focused pane's active tab and its tracker id.
fn active_tab(d: &Value) -> Option<(Value, String)> {
    let tabs = &d["shell"]["tabs"];
    let focused = tabs["focused"].as_u64()?;
    let pane = (tabs["panes"].as_array().into_iter().flatten())
        .find(|p| p["id"].as_u64() == Some(focused))?;
    let active = pane["active"].as_u64()?;
    (pane["tabs"].as_array().into_iter().flatten())
        .find(|t| t["id"].as_u64() == Some(active))
        .map(|t| (t.clone(), format!("tab:{focused}:{active}")))
}

/// Whether the desktop's session registry lists `id`.
fn lists(shell: &mut Shell, id: &str) -> bool {
    let id = id.to_string();
    shell.nav(move |n, _, cx| {
        (n.sessions.read(cx).last()).is_some_and(|rows| rows.iter().any(|a| a.session.id == id))
    })
}

fn shows(d: &Value, step: &str) -> bool {
    at(d, step) && tour(d)["active"]["search"] == json!("found") && painted(d, "tour-highlight")
}

fn help_tour(shell: &mut Shell) -> bool {
    shell.chord("search.open");
    shell.type_text("Take the Tour");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "search:command:help.tour"));
    listed && shell.click("search:command:help.tour")
}

/// Esc goes to the shell when no field holds focus.
fn escape(shell: &mut Shell) {
    shell.nav(|n, window, cx| n.focus_handle(cx).focus(window, cx));
    shell.key("escape");
}

#[test]
fn gpui_tour() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_tour", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let row = format!("projects:{project}");
    let mut shell = Shell::open_fresh(&io, &sandbox);

    j.step("Help › Take the tour starts first run at its intro");
    let (card, _) = shell.wait(SETTLE, |d| {
        d["tour"]["decided"] == json!(true) && painted(d, &row)
    });
    let picked = help_tour(&mut shell);
    let (intro, d) = shell.wait(SETTLE, |d| at(d, "fr.intro") && painted(d, "tour-coach"));
    j.guard(
        "the intro shows unanchored over the scrim, with no card open",
        card && picked
            && intro
            && tour(&d)["view"]["intro"] == json!(true)
            && !painted(&d, "whats-new")
            && !painted(&d, "release-notes"),
        json!({ "active": active(&d), "anchored": tour(&d)["view"]["anchored"] }),
    );
    j.guard(
        "first run walks all nine steps, with none skipped",
        tour(&d)["firstRun"]["stepIds"]
            == json!([
                "fr.intro",
                "fr.how",
                "fr.open",
                "fr.prompt",
                "fr.expand",
                "fr.handoff",
                "fr.agent",
                "fr.stats",
                "fr.report"
            ])
            && tour(&d)["active"]["total"] == json!(9),
        json!({ "stepIds": tour(&d)["firstRun"]["stepIds"], "skipped": tour(&d)["skipped"] }),
    );

    j.step("Next and Back move between steps");
    shell.click("tour-next");
    let (how, _) = shell.wait(SETTLE, |d| at(d, "fr.how"));
    shell.click("tour-back");
    let (back, _) = shell.wait(SETTLE, |d| at(d, "fr.intro") && !painted(d, "tour-back"));
    j.guard(
        "Next goes to the Lead's jobs and Back returns to the intro, which has no Back",
        how && back,
        json!({}),
    );

    j.step("the project step points at the project's row and waits for a click on it");
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.how"));
    shell.click("tour-next");
    let (found, d) = shell.wait(SETTLE, |d| {
        at(d, "fr.open")
            && tour(d)["active"]["search"] == json!("found")
            && painted(d, "tour-highlight")
    });
    j.guard(
        "it is anchored at the project's sidebar row, outlined 2px out, with the coach mark to its right",
        found && tour(&d)["active"]["target"] == json!(row) && outlines(&mut shell, &row) && tour(&d)["view"]["side"] == json!("right"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"] }),
    );
    shell.click("tour-next");
    let d = shell.dump();
    j.guard(
        "Next does nothing until the try-it is done",
        at(&d, "fr.open")
            && tour(&d)["active"]["tryIt"] == json!("waiting")
            && tour(&d)["view"]["canAdvance"] == json!(false),
        json!({ "tryIt": tour(&d)["active"]["tryIt"] }),
    );
    shell.click(&row);
    let (opened, d) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "a click on the row opens its board and completes the step",
        opened && d["shell"]["route"]["page"] == json!("board"),
        json!({ "page": d["shell"]["route"]["page"] }),
    );

    j.step("the Lead step points at the dock, fills its box, and completes on a sent message");
    shell.click("tour-next");
    let (docked, d) = shell.wait(SETTLE, |d| {
        at(d, "fr.prompt")
            && tour(d)["active"]["search"] == json!("found")
            && painted(d, "tour-highlight")
    });
    j.guard(
        "it is anchored at the Lead's dock, with the coach mark above it",
        docked
            && tour(&d)["active"]["target"] == json!("lead-dock")
            && outlines(&mut shell, "lead-dock")
            && tour(&d)["view"]["side"] == json!("top"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"] }),
    );
    let says = |id: &str| {
        let step = by_id(id).expect("a tour step");
        let done = step.try_it.as_ref().map_or("", |t| t.done);
        format!("{}\n{done}", step.body)
    };
    let (open, dock) = (says("fr.open"), says("fr.prompt"));
    let shut = d["shell"]["lead"]["dock"] == json!("closed")
        && d["shell"]["lead"]["session"].is_null()
        && !painted(&d, "lead-dock-expand");
    let claims = ["chat is open", "Lead’s chat over", "title line", "arrow"]
        .iter()
        .filter(|c| open.contains(**c) || dock.contains(**c))
        .collect::<Vec<_>>();
    j.guard(
        "with no Lead conversation yet, neither step speaks of an open chat or of a control the dock doesn't show",
        shut && claims.is_empty() && tour(&d)["view"]["also"].is_null(),
        json!({ "shut": shut, "claims": claims }),
    );
    shell.resize(1280.0, 420.0);
    shell.wait(Duration::from_millis(250), |_| false);
    let clear_of_dock = shell
        .bounds_of("tour-coach")
        .zip(shell.bounds_of("lead-dock"))
        .is_some_and(|(c, dock)| f32::from(c.bottom()) <= f32::from(dock.top()));
    j.guard(
        "in a short window, the dock step's card stays above the dock instead of covering its expand control",
        clear_of_dock,
        json!({ "clearOfDock": clear_of_dock }),
    );
    shell.resize(1280.0, 800.0);
    shell.wait(Duration::from_millis(250), |_| false);
    shell.click("tour-use-prompt");
    let d = shell.dump();
    j.guard(
        "Put it in the Lead's box puts the safe first task in the dock",
        d["shell"]["lead"]["ask"] == json!(SAFE_FIRST_TASK),
        json!({}),
    );
    shell.key("enter");
    let (sent, d) = shell.wait(LEAD_START, |d| {
        d["shell"]["lead"]["ask"] == json!("") && tour(d)["active"]["tryIt"] == json!("done")
    });
    j.guard(
        "sending it completes the step, and Next is enabled",
        sent && d["shell"]["toast"].is_null() && tour(&d)["view"]["canAdvance"] == json!(true),
        json!({ "tryIt": tour(&d)["active"]["tryIt"], "toast": d["shell"]["toast"] }),
    );
    j.guard(
        "the dock stays shut under the coach mark, rather than expanding on the send",
        d["shell"]["lead"]["dock"] == json!("closed") && outlines(&mut shell, "lead-dock"),
        json!({ "dock": d["shell"]["lead"]["dock"] }),
    );

    j.step("the expand step points at the dock's arrow and completes when the dock opens");
    shell.click("tour-next");
    let (arrow, d) = shell.wait(SETTLE, |d| shows(d, "fr.expand"));
    j.guard(
        "it is anchored at the expand arrow, with the coach mark above it, waiting for a click",
        arrow
            && tour(&d)["active"]["target"] == json!("lead-dock-expand")
            && outlines(&mut shell, "lead-dock-expand")
            && tour(&d)["view"]["side"] == json!("top")
            && tour(&d)["active"]["tryIt"] == json!("waiting"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"], "tryIt": tour(&d)["active"]["tryIt"] }),
    );
    shell.resize(1280.0, 420.0);
    shell.wait(Duration::from_millis(250), |_| false);
    let clear_of_expand = shell
        .bounds_of("tour-coach")
        .zip(shell.bounds_of("lead-dock-expand"))
        .is_some_and(|(c, e)| c.intersect(&e).is_empty());
    j.guard(
        "in a short window, the coach card does not cover the expand control",
        clear_of_expand,
        json!({ "clearOfExpand": clear_of_expand }),
    );
    shell.resize(1280.0, 800.0);
    shell.wait(Duration::from_millis(250), |_| false);
    shell.click("lead-dock-expand");
    let (opened, d) = shell.wait(SETTLE, |d| {
        tour(d)["active"]["tryIt"] == json!("done") && d["shell"]["lead"]["dock"] == json!("open")
    });
    j.guard(
        "a click on the arrow opens the dock and completes the step",
        opened,
        json!({ "dock": d["shell"]["lead"]["dock"], "tryIt": tour(&d)["active"]["tryIt"] }),
    );

    j.step("the handoff step points at the Running list and completes when the task's workstream appears");
    shell.click("tour-next");
    let (running, d) = shell.wait(SETTLE, |d| shows(d, "fr.handoff"));
    j.guard(
        "it is anchored at the Lead's Running list, with the coach mark to its left",
        running
            && tour(&d)["active"]["target"] == json!("lead-panel-running")
            && outlines(&mut shell, "lead-panel-running")
            && tour(&d)["view"]["side"] == json!("left")
            && tour(&d)["active"]["tryIt"] == json!("waiting"),
        json!({ "active": active(&d), "side": tour(&d)["view"]["side"], "tryIt": tour(&d)["active"]["tryIt"] }),
    );
    let (_, d) = shell.wait(SETTLE, |d| d["shell"]["lead"]["session"].is_string());
    let lead = text(&d, "/shell/lead/session");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let env = io
        .handle()
        .block_on(wait_agent_env(&sandbox, &lead, SETTLE));
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&env, false);
        mcp.initialize("2025-06-18").await;
        mcp
    });
    let task = text(
        &parsed(
            &io.handle()
                .block_on(mcp.call("create_workstream", json!({ "title": "Tour task" }))),
        ),
        "/id",
    );
    j.alias(&task, "$TASK");
    let (spawned, d) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "the new workstream completes the step and becomes the tour's task",
        spawned && tour(&d)["tourWorkstreamId"] == json!(task),
        json!({ "tryIt": tour(&d)["active"]["tryIt"], "tourWorkstreamId": tour(&d)["tourWorkstreamId"] }),
    );

    j.step("the agent step opens the task agent's tab");
    let agent = text(
        &parsed(&io.handle().block_on(mcp.call(
            "spawn_agent",
            json!({ "prompt": "Tour task", "workstream_id": task }),
        ))),
        "/sessionId",
    );
    j.alias(&agent, "$AGENT");
    // Listed first, or the workstream's seed opens the tab.
    let deadline = std::time::Instant::now() + SETTLE;
    while !lists(&mut shell, &agent) && std::time::Instant::now() < deadline {
        shell.wait(Duration::from_millis(100), |_| false);
    }
    let listed = lists(&mut shell, &agent);
    let rows = io.handle().block_on(client.list_active_sessions());
    j.guard(
        "the Lead's child names the Lead's session as its parent, which is how the tour finds it",
        rows.is_ok_and(|rows| {
            rows.iter().any(|a| {
                a.session.id == agent && a.session.parent_session_id.as_deref() == Some(&lead)
            })
        }),
        json!({}),
    );
    shell.click("tour-next");
    let (shown, d) = shell.wait(SETTLE, |d| {
        shows(d, "fr.agent")
            && active_tab(d).is_some_and(|(tab, id)| {
                tab["key"] == json!(agent) && tour(d)["active"]["target"] == json!(id)
            })
    });
    let tab = active_tab(&d).map(|(_, id)| id).unwrap_or_default();
    j.guard(
        "it opens the task's workstream with the agent's tab active, and outlines that tab",
        listed
            && shown
            && d["shell"]["route"]["workstream"] == json!(task)
            && outlines(&mut shell, &tab),
        json!({ "route": d["shell"]["route"], "active": active(&d), "tab": active_tab(&d).map(|(t, _)| t["key"].clone()) }),
    );
    // The stub's title model names every session this.
    let named = |d: &Value| {
        active_tab(d)
            .is_some_and(|(tab, _)| tab["key"] == json!(agent) && tab["title"] == json!("Goal E2E"))
    };
    let (titled, d) = shell.wait(SETTLE, named);
    j.guard(
        "the agent's tab takes the title the server gave its session",
        titled,
        json!({ "title": active_tab(&d).map(|(t, _)| t["title"].clone()) }),
    );

    j.step("the stats step goes back to the board's open dock and points at the host's stats");
    shell.click("tour-next");
    let (stats, d) = shell.wait(SETTLE, |d| {
        shows(d, "fr.stats") && !tour(d)["view"]["also"].is_null()
    });
    j.guard(
        "it is anchored at the Lead's host stats, to their left, on the board with the dock open",
        stats
            && d["shell"]["route"]["page"] == json!("board")
            && d["shell"]["lead"]["dock"] == json!("open")
            && tour(&d)["active"]["target"] == json!("lead-panel-host")
            && outlines(&mut shell, "lead-panel-host")
            && tour(&d)["view"]["side"] == json!("left"),
        json!({ "page": d["shell"]["route"]["page"], "dock": d["shell"]["lead"]["dock"], "active": active(&d), "side": tour(&d)["view"]["side"] }),
    );
    j.guard(
        "its also chip outlines the status bar's Server button",
        also_at(&mut shell, &d, "status"),
        json!({ "also": !tour(&d)["view"]["also"].is_null() }),
    );

    j.step("the report step completes once the task's workstream is archived");
    shell.click("tour-next");
    let (report, d) = shell.wait(SETTLE, |d| shows(d, "fr.report"));
    j.guard(
        "it is anchored at the Running list and waits for the Lead's report",
        report
            && tour(&d)["active"]["target"] == json!("lead-panel-running")
            && tour(&d)["active"]["tryIt"] == json!("waiting"),
        json!({ "active": active(&d), "tryIt": tour(&d)["active"]["tryIt"] }),
    );
    io.handle()
        .block_on(j.call(
            &client,
            Request::ArchiveWorkstream {
                id: task.clone(),
                skip_scripts: false,
            },
        ))
        .expect("archive the task's workstream");
    let (answered, d) = shell.wait(SETTLE, |d| tour(d)["active"]["tryIt"] == json!("done"));
    j.guard(
        "archiving the task's workstream completes the step, and Finish is enabled",
        answered && tour(&d)["view"]["canAdvance"] == json!(true),
        json!({ "tryIt": tour(&d)["active"]["tryIt"] }),
    );

    j.step("back on the agent step, an archived task says its agent already finished");
    shell.click("tour-back");
    shell.wait(SETTLE, |d| at(d, "fr.stats"));
    shell.click("tour-back");
    let (notice, d) = shell.wait(SETTLE, |d| {
        at(d, "fr.agent") && tour(d)["view"]["notice"].is_string()
    });
    j.guard(
        "the step says the agent finished and its tab is closed, and points at nothing",
        notice
            && tour(&d)["view"]["notice"]
                == json!("The agent has already finished, and the Lead archived its workstream, so its tab is closed.")
            && !painted(&d, "tour-highlight"),
        json!({ "notice": tour(&d)["view"]["notice"], "highlight": painted(&d, "tour-highlight") }),
    );
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.stats"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| {
        at(d, "fr.report") && tour(d)["active"]["tryIt"] == json!("done")
    });
    shell.click("tour-next");
    let (finished, d) = shell.wait(SETTLE, |d| tour(d)["firstRun"]["status"] == json!("done"));
    j.guard(
        "Finish ends first run with each step's feature seen",
        finished
            && tour(&d)["seen"]
                == json!([
                    "critters.rings",
                    "lead.intro",
                    "lead.how",
                    "lead.open",
                    "lead.prompt",
                    "lead.expand",
                    "lead.panel.running",
                    "agent.tab",
                    "lead.panel.host",
                    "lead.report"
                ]),
        json!({ "firstRun": tour(&d)["firstRun"]["status"], "seen": tour(&d)["seen"] }),
    );

    j.step("Esc pauses, and Resume in the status bar returns to the same step");
    help_tour(&mut shell);
    shell.wait(SETTLE, |d| at(d, "fr.intro"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.how"));
    escape(&mut shell);
    let (paused, d) = shell.wait(SETTLE, |d| {
        tour(d)["firstRun"]["status"] == json!("paused") && painted(d, "tour-resume")
    });
    j.guard(
        "the tour pauses where it was, and the status bar offers Resume",
        paused
            && tour(&d)["paused"]
                == json!({ "path": "firstRun", "step": "fr.how", "index": 1, "total": 9 })
            && !painted(&d, "tour-coach"),
        json!({ "paused": tour(&d)["paused"] }),
    );
    shell.click("tour-resume");
    let (popover, _) = shell.wait(SETTLE, |d| painted(d, "tour-resume-resume"));
    shell.click("tour-resume-resume");
    let (resumed, d) = shell.wait(SETTLE, |d| at(d, "fr.how") && painted(d, "tour-coach"));
    j.guard(
        "Resume picks up at the same step, and the button goes",
        popover && resumed && !painted(&d, "tour-resume"),
        json!({ "active": active(&d) }),
    );

    j.step("Start over and Skip tour");
    escape(&mut shell);
    shell.wait(SETTLE, |d| painted(d, "tour-resume"));
    shell.click("tour-resume");
    shell.wait(SETTLE, |d| painted(d, "tour-resume-restart"));
    shell.click("tour-resume-restart");
    let (restarted, d) = shell.wait(SETTLE, |d| at(d, "fr.intro"));
    j.guard(
        "Start over runs first run again from its intro",
        restarted && tour(&d)["active"]["index"] == json!(0),
        json!({ "active": active(&d) }),
    );

    j.step(
        "clicking a project that opens a remembered workstream does not tick the Lead dock step",
    );
    let remembered = io
        .handle()
        .block_on(hyprlayer_e2e::flows::create_workstream(
            &mut j,
            &client,
            &project,
            "Remembered",
        ));
    let remembered_id = text(&remembered, "/item/id");
    j.alias(&remembered_id, "$REMEMBERED_WS");
    shell.nav({
        let (project, remembered_id) = (project.clone(), remembered_id.clone());
        move |nav, _, cx| {
            nav.go(
                hyprlayer_desktop::navigation::Route::workstream(&project, &remembered_id),
                cx,
            );
        }
    });
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
    });
    shell.nav(|nav, _, cx| nav.go(hyprlayer_desktop::navigation::Route::Home, cx));
    shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("home"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.how"));
    shell.click("tour-next");
    shell.wait(SETTLE, |d| at(d, "fr.open"));
    shell.click(&row);
    let (on_ws, d_ws) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
    });
    let still_waiting = tour(&d_ws)["active"]["tryIt"] == json!("waiting");
    shell.nav({
        let project = project.clone();
        move |nav, window, cx| nav.open_lead(&project, window, cx)
    });
    let (opened_board, d_board) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("board") && tour(d)["active"]["tryIt"] == json!("done")
    });
    j.guard(
        "the step stays waiting on the workstream and ticks only when the board opens",
        on_ws && still_waiting && opened_board,
        json!({
            "onWorkstreamTryIt": tour(&d_ws)["active"]["tryIt"],
            "onBoardTryIt": tour(&d_board)["active"]["tryIt"],
        }),
    );

    shell.click("tour-skip-tour");
    let (skipped, d) = shell.wait(SETTLE, |d| {
        tour(d)["firstRun"]["status"] == json!("skipped")
    });
    j.guard(
        "Skip tour ends it, with nothing left to resume",
        skipped
            && tour(&d)["active"].is_null()
            && tour(&d)["paused"].is_null()
            && !painted(&d, "tour-resume"),
        json!({ "firstRun": tour(&d)["firstRun"]["status"] }),
    );

    j.step("Review keyboard shortcuts (Down, j, v) keep working while a Lead tour step shows");
    let wt = std::path::PathBuf::from(text(&remembered, "/item/worktreePath"));
    std::fs::write(wt.join("a.rs"), "pub fn a() {}\n").expect("write a.rs");
    std::fs::write(wt.join("b.rs"), "pub fn b() {}\n").expect("write b.rs");
    std::fs::write(wt.join("c.rs"), "pub fn c() {}\n").expect("write c.rs");
    shell.nav({
        let (project, remembered_id) = (project.clone(), remembered_id.clone());
        move |nav, _, cx| {
            nav.go(
                hyprlayer_desktop::navigation::Route::workstream(&project, &remembered_id),
                cx,
            );
        }
    });
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(remembered_id)
    });
    shell.chord("ws.review");
    let (review_open, _) = shell.wait(SETTLE, |d| {
        d["shell"]["review"]["selected"] == json!("a.rs")
    });
    let desktop = shell.desktop.clone();
    let win = shell.window;
    let _ = shell.cx.update_window(win.into(), |_, _, cx| {
        desktop.update(cx, |d, cx| {
            d.tour.update(cx, |t, cx| t.take_the_tour(cx));
        });
    });
    let (lead_shown, _) = shell.wait(SETTLE, |d| at(d, "fr.intro") && painted(d, "tour-coach"));
    shell.key("down");
    let (down_ok, _) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["review"]["selected"] == json!("b.rs")
    });
    shell.key("j");
    let (j_ok, _) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["review"]["selected"] == json!("c.rs")
    });
    shell.key("v");
    let (v_ok, d_rev) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["review"]["files"]
            .as_array()
            .and_then(|f| f.iter().find(|f| f["path"] == json!("c.rs")))
            .is_some_and(|f| f["viewed"] == json!(true))
    });
    shell.key("escape");
    let (review_tour_paused, _) =
        shell.wait(Duration::from_secs(2), |d| tour(d)["active"].is_null());
    shell.chord("search.open");
    let (search_after_review_tour, _) = shell.wait(Duration::from_secs(2), |d| {
        d["shell"]["overlay"].is_object() && painted(d, "overlay")
    });
    shell.key("escape");
    j.guard(
        "Down, j, and v work in Review while a Lead tour step shows, and Escape + search still work after",
        review_open
            && lead_shown
            && down_ok
            && j_ok
            && v_ok
            && review_tour_paused
            && search_after_review_tour,
        json!({
            "reviewOpen": review_open,
            "leadShown": lead_shown,
            "downOk": down_ok,
            "jOk": j_ok,
            "vOk": v_ok,
            "selected": d_rev["shell"]["review"]["selected"],
            "reviewTourPaused": review_tour_paused,
            "searchAfterReviewTour": search_after_review_tour,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}
