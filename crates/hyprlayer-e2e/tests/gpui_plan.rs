//! The aside's Plan panel and the goal tab: draft, Build until met, tracking, check-offs and the
//! goal sheet, and that a failed action writes nothing. A stub agent only supplies the session
//! that names the plan. Needs `--features gpui`.

use std::path::Path;
use std::time::{Duration, SystemTime};

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::plans::{plan_session, shared_thoughts, PLAN};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const COUNTER_COMMAND: &str = r#"test "$(cat counter.txt)" -ge 3"#;
const DIR_COMMAND: &str = "test -d .";

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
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

/// The shown tab's composer chips as `<label>:<role>`, a `?` marking a suggestion.
fn chips(dump: &Value) -> Vec<String> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|pane| {
        (pane["tabs"].as_array().into_iter().flatten()).filter(|t| t["id"] == pane["active"])
    })
    .flat_map(|t| {
        t["view"]["composer"]["docs"]
            .as_array()
            .into_iter()
            .flatten()
    })
    .map(|d| {
        let tag = if d["suggested"] == true { "?" } else { "" };
        format!(
            "{}:{}{tag}",
            d["label"].as_str().unwrap_or_default(),
            d["role"].as_str().unwrap_or_default()
        )
    })
    .collect()
}

fn titles(dump: &Value) -> Vec<String> {
    tabs(dump)
        .iter()
        .filter_map(|t| t["title"].as_str().map(str::to_string))
        .collect()
}

fn active_kind(dump: &Value) -> Option<String> {
    let t = &dump["shell"]["tabs"];
    let focused = t["focused"].as_u64()?;
    let pane = t["panes"]
        .as_array()?
        .iter()
        .find(|p| p["id"].as_u64() == Some(focused))?;
    let active = pane["active"].as_u64()?;
    pane["tabs"]
        .as_array()?
        .iter()
        .find(|t| t["id"].as_u64() == Some(active))?["kind"]
        .as_str()
        .map(str::to_string)
}

fn on_disk(path: &Path) -> (String, Option<SystemTime>) {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    (content, modified)
}

fn changed_lines(before: &str, after: &str) -> Vec<(String, String)> {
    before
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
}

#[test]
fn gpui_plan() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_plan", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[("README.md", "# demo\n"), ("app/marker.txt", "here\n")],
    );
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created =
        io.handle()
            .block_on(create_workstream(&mut j, &client, &project, "Plan surface"));
    let ws = text(&created, "/item/id");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan = shared.join("plans").join("counter.md");
    std::fs::create_dir_all(plan.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&plan, PLAN.replace("status: active", "status: draft")).expect("write the plan");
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
    let anchor = io.handle().block_on(plan_session(
        &mut j,
        &client,
        &ws,
        &plan_path,
        "$PLAN_SESSION",
    ));
    let chip_id = format!("plan-chip:{plan_path}");
    let mut shell = Shell::open(&io, &sandbox);

    j.step("a tab's composer shows the docs that tab carries, not the workstream's");
    let project_row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let ws_row = format!("workstreams:{ws}");
    let (_, _) = shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    let (opened, d) = shell.wait(SETTLE, |d| painted(d, "composer:send"));
    j.guard(
        "the workstream's attached plan is no chip until a tab carries it",
        listed && opened && !painted(&d, &chip_id),
        json!({ "page": d["shell"]["route"]["page"], "chip": painted(&d, &chip_id) }),
    );
    let kept_tab = shell.seed_doc_tab(&ws, &[(&plan_path, "plan")]);
    let (chip, d) = shell.wait(SETTLE, |d| painted(d, &chip_id));
    let bare = shell.chord("tab.select1").1;
    let (unseeded, d2) = shell.wait(SETTLE, |d| !painted(d, &chip_id));
    j.guard(
        "a tab seeded with a plan, as approving one seeds its stage tab, shows that plan alone",
        kept_tab > 0 && chip && bare && unseeded,
        json!({ "seeded": painted(&d, &chip_id), "other": painted(&d2, &chip_id) }),
    );

    j.step("the chip's ✕ detaches it from one tab, and only that tab");
    // A second tab carrying the plan, so the first keeps its chip for the steps that follow.
    let detached_tab = shell.seed_doc_tab(&ws, &[(&plan_path, "plan")]);
    let (offered, _) = shell.wait(SETTLE, |d| painted(d, &chip_id));
    let detached = shell.click(&format!("doc-detach:{plan_path}"));
    let (dropped, _) = shell.wait(SETTLE, |d| !painted(d, &chip_id));
    let first = shell.show_tab(kept_tab);
    let (kept, _) = shell.wait(SETTLE, |d| painted(d, &chip_id));
    let back = shell.show_tab(detached_tab);
    let (still_gone, d) = shell.wait(SETTLE, |d| !painted(d, &chip_id));
    j.guard(
        "the chip goes from the tab that detached it and stays, while the other keeps its own",
        detached_tab > 0 && offered && detached && dropped && first && kept && back && still_gone,
        json!({ "chip": painted(&d, &chip_id) }),
    );
    // Back to the tab that kept it, so the plan steps below read its composer.
    let closed = shell.chord("tab.close").1 && shell.show_tab(kept_tab);
    let (alone, d) = shell.wait(SETTLE, |d| painted(d, &chip_id));
    j.guard(
        "closing the detached tab leaves the other with its chip",
        closed && alone,
        json!({ "chip": painted(&d, &chip_id) }),
    );

    j.step("the plan opens in draft, and opening it writes nothing");
    let before = on_disk(&plan);
    shell.show_plan(&ws, &anchor);
    let (ready, d) = shell.wait(SETTLE, |d| {
        let v = view(d, "plan");
        v["mode"] == "draft" && v["approve"]["blocked"].is_null() && v["approve"]["shown"] == true
    });
    let v = view(&d, "plan");
    let labels: Vec<&str> = v["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["label"].as_str())
        .collect();
    j.guard(
        "the aside shows its Plan panel over the plan's file",
        ready && d["shell"]["aside"]["view"] == "plan" && view(&d, "plan")["file"] == "counter.md",
        json!({ "aside": d["shell"]["aside"]["view"], "file": view(&d, "plan")["file"] }),
    );
    j.guard(
        "draft shows every phase with its checks, and Approve & build is ready",
        labels == ["1", "2", "3", "4"]
            && v["file"] == "counter.md"
            && v["title"] == "Counter plan"
            && v["status"] == "draft"
            && v["progressLabel"] == "0 of 8 automated · 0 of 3 manual"
            && v["phases"][0]["rows"][1]["check"] == "manual",
        json!({
            "file": v["file"],
            "status": v["status"],
            "phases": v["phases"],
            "progressLabel": v["progressLabel"],
            "approve": v["approve"],
            "buildMode": v["buildMode"],
        }),
    );
    j.guard(
        "the fenced box is no row",
        !v.to_string().contains("inside a fence"),
        json!({}),
    );
    let after = on_disk(&plan);
    j.guard(
        "opening the plan left its bytes and mtime alone",
        before == after,
        json!({ "same": before == after }),
    );

    j.step("Build until met derives the plan's commands, and a scope change re-derives");
    shell.click("plan-build-mode:until");
    let (derived, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["until"]["commands"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
    });
    let until = view(&d, "plan")["until"].clone();
    j.guard(
        "every phase's command, Settings' limits for Claude",
        derived
            && until["scope"] == "all"
            && until["commands"].as_array().map(Vec::len) == Some(5)
            && until["commands"][0] == COUNTER_COMMAND
            && until["limits"]
                == json!({ "iterations": 10, "costUsd": 10.0, "tokens": null, "activeSecs": 3600 }),
        json!({ "until": until }),
    );
    shell.click("plan-scope:one");
    let (one, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["until"]["commands"] == json!([COUNTER_COMMAND])
    });
    j.guard(
        "one phase scopes to the first unfinished one",
        one && view(&d, "plan")["until"]["phases"] == json!(["1"]),
        json!({ "until": view(&d, "plan")["until"] }),
    );
    shell.click("plan-one:2");
    let (two, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["until"]["commands"] == json!([DIR_COMMAND])
    });
    j.guard(
        "picking phase 2 re-derives its command alone",
        two && view(&d, "plan")["until"]["phases"] == json!(["2"]),
        json!({ "until": view(&d, "plan")["until"] }),
    );
    let after = on_disk(&plan);
    j.guard(
        "deriving wrote nothing",
        before == after,
        json!({ "same": before == after }),
    );

    j.step("with the server gone, a goal sheet's start and both builds fail and keep their state");
    let reviewed = shell.click("plan-review");
    let (sheet, _) = shell.wait(SETTLE, |d| {
        let g = view(d, "goal");
        g["mode"] == "start" && g["ready"] == true && g["blocked"].is_null()
    });
    shell.click("goal-nav:goal");
    shell.click("goal-condition");
    shell.key(select_all());
    shell.key("backspace");
    shell.type_text("Phase 2 stays put");
    let (edited, d) = shell.wait(SETTLE, |d| {
        view(d, "goal")["fields"]["condition"] == "Phase 2 stays put"
    });
    let fields = view(&d, "goal")["fields"].clone();
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let submitted = shell.click("goal-submit");
    let (failed, d) = shell.wait(SETTLE, |d| {
        view(d, "goal")["error"].is_string() && view(d, "goal")["busy"] == false
    });
    let g = view(&d, "goal");
    j.guard(
        "the goal tab stays open with its condition and work prompt, and says why",
        reviewed
            && sheet
            && edited
            && killed
            && lost
            && submitted
            && failed
            && active_kind(&d).as_deref() == Some("goal")
            && g["fields"]["condition"] == fields["condition"]
            && g["fields"]["workPrompt"] == fields["workPrompt"]
            && painted(&d, "goal-error"),
        json!({
            "error": g["error"],
            "busy": g["busy"],
            "condition": g["fields"]["condition"],
            "workPromptKept": g["fields"]["workPrompt"] == fields["workPrompt"],
        }),
    );
    shell.click("goal-cancel");
    let (back, d) = shell.wait(SETTLE, |d| {
        view(d, "goal").is_null() && active_kind(d).as_deref() == Some("session")
    });
    let v = view(&d, "plan");
    let ready = back
        && v["until"]["commands"] == json!([DIR_COMMAND])
        && v["approve"] == json!({ "shown": true, "blocked": null });
    let started = shell.click("plan-approve-until");
    let (failed, d) = shell.wait(SETTLE, |d| {
        let v = view(d, "plan");
        v["error"].is_string() && v["busy"]["starting"] == false
    });
    let v = view(&d, "plan");
    j.guard(
        "Build until met writes nothing, says why, and stays offered",
        ready
            && started
            && failed
            && on_disk(&plan) == before
            && v["busy"]["approving"] == false
            && v["approve"] == json!({ "shown": true, "blocked": null })
            && v["until"]["commands"] == json!([DIR_COMMAND])
            && painted(&d, "plan-error"),
        json!({ "error": v["error"], "busy": v["busy"], "approve": v["approve"] }),
    );
    shell.click("plan-error-dismiss");
    let (dismissed, _) = shell.wait(SETTLE, |d| view(d, "plan")["error"].is_null());
    shell.click("plan-build-mode:once");
    let approved = shell.click("plan-approve");
    let (failed, d) = shell.wait(SETTLE, |d| {
        let v = view(d, "plan");
        v["error"].is_string() && v["busy"]["approving"] == false
    });
    let v = view(&d, "plan");
    j.guard(
        "Approve & build writes nothing, says why, and stays offered",
        dismissed
            && approved
            && failed
            && on_disk(&plan) == before
            && v["busy"]["starting"] == false
            && v["approve"] == json!({ "shown": true, "blocked": null })
            && painted(&d, "plan-error"),
        json!({ "error": v["error"], "busy": v["busy"], "approve": v["approve"] }),
    );
    shell.click("plan-error-dismiss");
    shell.click("plan-build-mode:until");
    drop(server);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    shell.click("recovery-retry");
    let (connected, d) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected" && view(d, "plan")["error"].is_null()
    });
    let goals = io
        .handle()
        .block_on(client.list_goals(Some(ws.clone()), false))
        .expect("list_goals");
    j.guard(
        "back on a server, no goal was started",
        connected && goals.is_empty() && view(&d, "plan")["mode"] == "draft",
        json!({ "goals": goals.len(), "mode": view(&d, "plan")["mode"] }),
    );

    j.step("an active plan tracks its boxes and offers its goals");
    std::fs::write(&plan, PLAN).expect("mark the plan active");
    let (tracking, d) = shell.wait(SETTLE, |d| view(d, "plan")["mode"] == "tracking");
    let v = view(&d, "plan");
    j.guard(
        "the stage badge, the phase line, the progress and the open manual checks",
        tracking
            && v["badge"] == "Build"
            && v["phaseLine"] == "Phase 1 of 4"
            && v["progress"] == json!([0, 22])
            && v["openManual"] == json!(["P1.2", "P2.3", "P3.4"]),
        json!({
            "badge": v["badge"],
            "phaseLine": v["phaseLine"],
            "progress": v["progress"],
            "progressLabel": v["progressLabel"],
            "openManual": v["openManual"],
            "approve": v["approve"],
        }),
    );
    j.guard(
        "no goal builds it, so the plan and each phase can run until met",
        v["goalAction"] == "Run plan until met" && v["phaseActions"] == json!(["1", "2", "3", "4"]),
        json!({ "goalAction": v["goalAction"], "phaseActions": v["phaseActions"] }),
    );
    j.guard(
        "the current phase is open and the rest are collapsed",
        v["phases"]
            .as_array()
            .is_some_and(|p| p.iter().map(|p| p["collapsed"] == true).eq([false, true, true, true])),
        json!({ "collapsed": v["phases"].as_array().map(|p| p.iter().map(|p| p["collapsed"].clone()).collect::<Vec<_>>()) }),
    );

    j.step("checking a manual box off writes [x] and moves the progress");
    let (active, _) = on_disk(&plan);
    shell.click("plan-check:P1.2");
    let (moved, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["progress"] == json!([2, 22])
            && view(d, "plan")["busy"]["checking"] == json!([])
    });
    let (checked, _) = on_disk(&plan);
    let v = view(&d, "plan");
    j.guard(
        "exactly the clicked box is ticked on disk",
        changed_lines(&active, &checked)
            == [(
                "- [ ] The counter reads well".to_string(),
                "- [x] The counter reads well".to_string(),
            )],
        json!({ "changed": changed_lines(&active, &checked) }),
    );
    j.guard(
        "the progress and the open manual checks follow the disk",
        moved
            && v["progressLabel"] == "0 of 8 automated · 1 of 3 manual"
            && v["openManual"] == json!(["P2.3", "P3.4"]),
        json!({ "progress": v["progress"], "progressLabel": v["progressLabel"], "openManual": v["openManual"] }),
    );

    j.step("Run phase until met opens the goal sheet, which validates and cancels");
    shell.click("plan-phase-goal:2");
    let (sheet, d) = shell.wait(SETTLE, |d| {
        view(d, "goal")["ready"] == true
            && view(d, "goal")["title"] == "Start a goal · Counter plan"
    });
    let g = view(&d, "goal");
    let nav: Vec<Value> = g["nav"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| json!([n["id"], n["count"]]))
        .collect();
    j.guard(
        "a goal tab opens on phase 2 with its checks, the whole plan's and its manual one",
        sheet
            && active_kind(&d).as_deref() == Some("goal")
            && g["title"] == "Start a goal · Counter plan"
            && g["page"] == "phase:2"
            && nav
                == [
                    json!(["goal", null]),
                    json!(["phase:2", "2"]),
                    json!(["other", "1"]),
                    json!(["manual", "1"]),
                ]
            && g["manual"] == json!(["Nobody minds the file"])
            && g["checksOn"] == 3
            && g["blocked"].is_null(),
        json!({
            "title": g["title"],
            "page": g["page"],
            "nav": nav,
            "manual": g["manual"],
            "checksOn": g["checksOn"],
            "file": g["file"],
            // The work prompt names the plan's absolute path, which no alias spells alike on Windows.
            "condition": g["fields"]["condition"],
            "limits": [g["fields"]["iterations"], g["fields"]["budget"], g["fields"]["minutes"], g["fields"]["unit"]],
            "runIn": g["runIn"],
        }),
    );
    shell.click("goal-nav:goal");
    shell.click("goal-condition");
    shell.key(select_all());
    shell.key("backspace");
    let (cleared, d) = shell.wait(SETTLE, |d| view(d, "goal")["fields"]["condition"] == "");
    j.guard(
        "a cleared condition blocks the submit",
        cleared && view(&d, "goal")["blocked"] == "A goal needs a condition.",
        json!({ "blocked": view(&d, "goal")["blocked"] }),
    );
    shell.type_text("Phase 2 keeps the counter");
    let (typed, d) = shell.wait(SETTLE, |d| view(d, "goal")["blocked"].is_null());
    j.guard(
        "a typed condition lifts it",
        typed && view(&d, "goal")["fields"]["condition"] == "Phase 2 keeps the counter",
        json!({ "condition": view(&d, "goal")["fields"]["condition"] }),
    );
    shell.click("goal-nav:phase:2");
    shell.click("goal-phase-on:2");
    let (off, d) = shell.wait(SETTLE, |d| view(d, "goal")["phaseOff"] == json!(["2"]));
    let g = view(&d, "goal");
    j.guard(
        "phase 2 switched off drops its command and boxes, leaving the evaluator",
        off && g["checksOn"] == 1
            && g["checks"] == json!([{ "kind": "evaluator", "model": null }])
            && g["nav"][1]["off"] == true
            && g["nav"][1]["count"] == "0/2"
            && g["blocked"].is_null(),
        json!({ "checks": g["checks"], "nav": g["nav"][1], "blocked": g["blocked"] }),
    );
    shell.click("goal-nav:other");
    shell.click("goal-add");
    let (adding, d) = shell.wait(SETTLE, |d| view(d, "goal")["editing"].is_u64());
    let id = view(&d, "goal")["editing"].as_u64().unwrap_or_default();
    shell.click(&format!("goal-command:{id}"));
    shell.type_text("test -f marker.txt");
    shell.click(&format!("goal-dir:{id}"));
    shell.type_text(".\\app\\");
    let (added, d) = shell.wait(SETTLE, |d| view(d, "goal")["checksOn"] == 2);
    let g = view(&d, "goal");
    j.guard(
        "an added command runs from its `.\\app\\` dir, normalised to `app`",
        adding
            && added
            && g["checks"][1]
                == json!({
                    "kind": "command", "command": "test -f marker.txt", "label": null,
                    "cwd": "app", "phases": [], "timeoutSecs": 600,
                })
            && g["blocked"].is_null(),
        json!({ "checks": g["checks"], "blocked": g["blocked"] }),
    );
    shell.click("goal-cancel");
    let (closed, d) = shell.wait(SETTLE, |d| {
        view(d, "goal").is_null()
            && active_kind(d).as_deref() == Some("session")
            && view(d, "plan")["file"] == "counter.md"
    });
    let (cancelled, _) = on_disk(&plan);
    j.guard(
        "Cancel closes the goal tab, back on the plan, and starts nothing",
        closed && cancelled == checked,
        json!({ "titles": titles(&d), "active": active_kind(&d) }),
    );
    let goals = io
        .handle()
        .block_on(client.list_goals(Some(ws.clone()), false))
        .expect("list_goals");
    j.guard(
        "no goal was started",
        goals.is_empty(),
        json!({ "goals": goals.len() }),
    );

    j.step("Cancel on the workstream's only tab, a goal sheet, leaves a fresh agent tab");
    shell.click("plan-phase-goal:2");
    let (reopened, _) = shell.wait(SETTLE, |d| view(d, "goal")["ready"] == true);
    let pressed = shell.close_tabs_but("goal");
    let (sole, _) = shell.wait(SETTLE, |d| tabs(d).len() == 1);
    shell.click("goal-cancel");
    let (fresh, d) = shell.wait(SETTLE, |d| view(d, "goal").is_null());
    let left: Vec<Value> = tabs(&d)
        .iter()
        .map(|t| json!([t["kind"], t["key"], t["title"]]))
        .collect();
    // The number the fresh tab takes counts every tab the scenario opened, docs tabs included.
    let only_agent = (left.len() == 1)
        && left[0][0] == "session"
        && left[0][1].is_null()
        && left[0][2].as_str().is_some_and(|t| t.starts_with("Agent"));
    j.guard(
        "the goal tab closes into one unstarted agent tab",
        reopened && pressed && sole && fresh && only_agent,
        json!({ "tabs": left }),
    );
    // That tab carries no docs, so the plan's chip is seeded again beside it.
    shell.seed_doc_tab(&ws, &[(&plan_path, "plan")]);
    shell.wait(SETTLE, |d| painted(d, &chip_id));
    shell.show_plan(&ws, &anchor);
    shell.wait(SETTLE, |d| {
        view(d, "plan")["openManual"] == json!(["P2.3", "P3.4"])
    });

    j.step("a chip reads its own label and role, whatever its doc is titled");
    let research = shared.join("research").join("2026-01-01-auth-notes.md");
    std::fs::create_dir_all(research.parent().expect("a research dir"))
        .expect("create the research dir");
    std::fs::write(&research, "# Auth notes\n").expect("write the research doc");
    let research_path = research.display().to_string();
    j.alias(&research_path, "$RESEARCH");
    let research_chip = format!("doc-chip:{research_path}");
    let roles_tab = shell.seed_doc_tab(&ws, &[(&plan_path, "plan"), (&research_path, "research")]);
    let (roled, d) = shell.wait(SETTLE, |d| {
        painted(d, &chip_id) && painted(d, &research_chip)
    });
    j.guard(
        "the plan's chip says `counter`, not the plan's title, and research gets a chip",
        roles_tab > 0 && roled && chips(&d) == ["counter:plan", "auth-notes:research"],
        json!({ "chips": chips(&d), "titles": titles(&d) }),
    );

    j.step("a second plan with the same file name gets its own chip and opens its own doc");
    let other = shared.join("archive").join("plans").join("counter.md");
    std::fs::create_dir_all(other.parent().expect("a plans dir"))
        .expect("create the second plans dir");
    std::fs::write(&other, PLAN.replace("status: active", "status: draft"))
        .expect("write the second plan");
    let other_path = other.display().to_string();
    j.alias(&other_path, "$OTHER_PLAN");
    // Whole paths, so the evidence reads the same with either separator.
    j.alias(&plan_path, "$PLAN");
    io.handle()
        .block_on(j.call(
            &client,
            Request::AttachWorkstreamDoc {
                id: ws.clone(),
                doc_path: other_path.clone(),
                role: "plan".into(),
            },
        ))
        .expect("attach_workstream_doc");
    let other_chip = format!("plan-chip:{other_path}");
    let both_tab = shell.seed_doc_tab(&ws, &[(&plan_path, "plan"), (&other_path, "plan")]);
    let (both, _) = shell.wait(SETTLE, |d| painted(d, &chip_id) && painted(d, &other_chip));
    shell.click(&other_chip);
    let (opened, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("library")
            && d["shell"]["library"]["selected"] == other_path.as_str()
    });
    j.guard(
        "two chips, and the second opens the Library at its own path, not the first's",
        both_tab > 0 && both && opened,
        json!({ "page": d["shell"]["route"]["page"], "selected": d["shell"]["library"]["selected"] }),
    );
    shell.click("rail-projects");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    shell.show_tab(both_tab);
    shell.show_plan(&ws, &anchor);
    shell.wait(SETTLE, |d| painted(d, "plan-check:P2.3"));

    j.step("with the server gone, a check-off writes nothing and says why");
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.click("plan-check:P2.3");
    let (failed, d) = shell.wait(SETTLE, |d| view(d, "plan")["error"].is_string());
    let (left, _) = on_disk(&plan);
    let v = view(&d, "plan");
    j.guard(
        "the plan stays shown, the error is inline, and the disk is untouched",
        killed
            && lost
            && failed
            && left == checked
            && v["mode"] == "tracking"
            && v["openManual"] == json!(["P2.3", "P3.4"])
            && v["busy"]["checking"] == json!([])
            && painted(&d, "plan-error"),
        json!({ "error": v["error"], "openManual": v["openManual"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
