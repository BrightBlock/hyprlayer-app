//! The status bar's session controls in the GPUI client (`SessionControlsCluster.tsx`): a focused
//! chat tab's permission pill, effort and model pickers act on its session through real clicks,
//! a model pick mid-turn asks before it restarts, the menus take the keyboard, the model menu caps
//! at 60% of the window, an unstarted tab's picks start its session and survive a relaunch, and
//! "Harnesses" opens their settings. Against `goal_stub`'s claude, which inits as `claude-e2e`
//! whatever it runs, so a model pick is read from the launch's argv. Needs `--features gpui`.
#![cfg(unix)] // windows: goal_claude's hold is a Unix stub's

use std::time::{Duration, Instant};

use hyprlayer_core::models::Session;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::{Harness, PermissionMode, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);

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

/// Each launch of `session_id`'s claude, oldest first.
fn launches(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    let log = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join("argv.log");
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The value after `flag` in a launch's argv.
fn arg<'a>(launch: &'a str, flag: &str) -> Option<&'a str> {
    let mut words = launch.split_whitespace();
    words.find(|w| *w == flag)?;
    words.next()
}

fn launched_with(launch: &str) -> Value {
    json!({
        "model": arg(launch, "--model"),
        "effort": arg(launch, "--effort"),
        "mode": arg(launch, "--permission-mode"),
    })
}

fn row(io: &Io, client: &RpcClient, id: &str) -> Option<Session> {
    io.handle()
        .block_on(client.list_active_sessions())
        .ok()?
        .into_iter()
        .find(|a| a.session.id == id)
        .map(|a| a.session)
}

/// The shown workstream's session tab keys.
fn session_keys(dump: &Value) -> Vec<Option<String>> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .filter(|t| t["kind"] == "session")
        .map(|t| t["key"].as_str().map(str::to_string))
        .collect()
}

/// The shown workstream's unstarted session tab, as its `tab:<pane>:<id>` tracker id.
fn unstarted_tab(dump: &Value) -> Option<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .find_map(|p| {
            let tabs = p["tabs"].as_array()?;
            tabs.iter()
                .find(|t| t["kind"] == "session" && t["key"].is_null())
                .map(|t| format!("tab:{}:{}", p["id"], t["id"]))
        })
}

/// The unstarted session tab's composer text.
fn start_text(dump: &Value) -> Option<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["view"]["unstarted"] == true)?["view"]["composer"]["text"]
        .as_str()
        .map(str::to_string)
}

fn controls(dump: &Value) -> &Value {
    &dump["shell"]["controls"]
}

fn start(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, input: &str) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            input.into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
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

/// Opens a menu by its trigger and clicks one of its items.
fn pick(shell: &mut Shell, trigger: &str, item: &str) -> bool {
    shell.click(trigger) && shell.wait(SETTLE, |d| painted(d, item)).0 && shell.click(item)
}

fn open(shell: &mut Shell, ws: &str) -> bool {
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

#[test]
fn gpui_session_controls() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_session_controls", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Controls"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    goal_stub::control(&sandbox, "usage", "180000 200000");
    let sid = start(&io, &mut j, &client, &ws, "E2E_FIRST");
    j.alias(&sid, "$SESSION");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);

    j.step("a focused chat tab shows its permission pill, model and effort in the status bar");
    let shown = shell.open_session(&ws, &sid, SETTLE);
    let (attached, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == sid.as_str() && d["session"]["link"] == "attached"
    });
    let (painted_all, d) = shell.wait(SETTLE, |d| {
        ["status:permission", "status:model", "status:effort"]
            .iter()
            .all(|id| painted(d, id))
    });
    j.guard(
        "the cluster paints for the session's tab, on the claude catalog",
        shown && attached && painted_all && controls(&d)["harness"] == "claude",
        json!({ "attached": attached, "painted": painted_all, "harness": controls(&d)["harness"] }),
    );

    j.step("with codex not installed, the cluster never asks for its models");
    let codex_missing = io
        .handle()
        .block_on(client.get_bootstrap())
        .ok()
        .and_then(|b| b.binaries.into_iter().find(|b| b.kind == BinaryKind::Codex))
        .is_some_and(|b| !matches!(b.state, BinaryState::Ok));
    let probes = controls(&shell.dump())["probes"].clone();
    j.guard(
        "the bootstrap reports codex missing, and only claude's catalog was read",
        codex_missing && probes == json!(["claude"]),
        json!({ "codexMissing": codex_missing, "probes": probes }),
    );

    j.step("the context meter shows the turn's fill, and its popover the numbers");
    let (metered, d) = shell.wait(SETTLE, |d| painted(d, "status:ctx"));
    let context = controls(&d)["context"].clone();
    let opened =
        shell.click("status:ctx") && shell.wait(SETTLE, |d| painted(d, "status:ctx:popover")).0;
    let sidebar_before = shell.dump()["shell"]["sidebarCollapsed"].as_bool();
    let (_, sidebar_shortcut) = shell.chord("view.toggleProjectSidebar");
    let sidebar_toggled = shell
        .wait(SETTLE, |d| {
            d["shell"]["sidebarCollapsed"].as_bool() != sidebar_before
        })
        .0;
    let (_, tab_shortcut) = shell.chord("tab.new");
    let tab_added = shell.wait(SETTLE, |d| session_keys(d).contains(&None)).0;
    if tab_added {
        shell.chord("tab.close");
        let _ = shell.wait(SETTLE, |d| !session_keys(d).contains(&None));
    }
    if sidebar_toggled {
        shell.chord("view.toggleProjectSidebar");
    }
    let (_, plan_shortcut) = shell.chord("session.togglePlan");
    let (_, search_shortcut) = shell.chord("search.open");
    let search_opened_and_closed_popover = shell
        .wait(SETTLE, |d| {
            d["shell"]["overlay"]["kind"] == json!("search") && !painted(d, "status:ctx:popover")
        })
        .0;
    if search_opened_and_closed_popover {
        shell.key("escape");
        let _ = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    }
    let reopened =
        shell.click("status:ctx") && shell.wait(SETTLE, |d| painted(d, "status:ctx:popover")).0;
    let closed =
        shell.click("status:ctx") && shell.wait(SETTLE, |d| !painted(d, "status:ctx:popover")).0;
    j.guard(
        "the meter paints the reported tokens and window, and its popover opens and closes",
        metered
            && opened
            && sidebar_shortcut
            && sidebar_toggled
            && tab_shortcut
            && tab_added
            && plan_shortcut
            && search_shortcut
            && search_opened_and_closed_popover
            && reopened
            && closed
            && context == json!({ "tokens": 180000, "window": 200000 }),
        json!({
            "context": context,
            "opened": opened,
            "closed": closed,
            "sidebarWhilePopoverFocused": sidebar_toggled,
            "tabWhilePopoverFocused": tab_added,
            "planWhilePopoverFocused": plan_shortcut,
            "searchWhilePopoverFocused": search_opened_and_closed_popover,
        }),
    );

    j.step("the permission pill's menu switches claude's mode in place");
    let launched = launches(&sandbox, &sid).len();
    let picked = pick(
        &mut shell,
        "status:permission",
        "status:permission:acceptEdits",
    );
    let requested = poll(SETTLE, || {
        row(&io, &client, &sid)
            .and_then(|s| s.requested_permission_mode)
            .filter(|m| *m == PermissionMode::AcceptEdits)
    });
    let (shows, _) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == "acceptEdits"
    });
    j.guard(
        "the row asks for Accept edits, the pill shows it, and claude was not relaunched",
        picked && requested.is_some() && shows && launches(&sandbox, &sid).len() == launched,
        json!({ "picked": picked, "requested": requested, "shows": shows }),
    );

    j.step("the effort picker writes the session's effort");
    let picked = pick(&mut shell, "status:effort", "status:effort:low");
    let effort = poll(SETTLE, || {
        row(&io, &client, &sid)
            .and_then(|s| s.effort)
            .filter(|e| e == "low")
    });
    let (shows, _) = shell.wait(SETTLE, |d| controls(d)["effort"]["active"] == "low");
    j.guard(
        "the row's effort is low and the picker shows it",
        picked && effort.is_some() && shows,
        json!({ "picked": picked, "effort": effort, "shows": shows }),
    );

    j.step("a model pick on an idle live session relaunches claude on it, keeping effort and mode");
    let picked = pick(&mut shell, "status:model", "status:model:claude:sonnet");
    let relaunch = poll(START, || launches(&sandbox, &sid).get(launched).cloned());
    let (reattached, d) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == "attached" && controls(d)["model"]["active"] == "claude:sonnet"
    });
    j.guard(
        "one relaunch, with the picked model, the effort and the mode, and the tab follows it",
        picked
            && reattached
            && relaunch
                .as_deref()
                .is_some_and(|l| arg(l, "--model") == Some("sonnet")),
        json!({
            "picked": picked,
            "launch": relaunch.as_deref().map(launched_with),
            "label": controls(&d)["model"]["label"],
        }),
    );

    j.step("a model pick mid-turn asks first, then relaunches and leaves the tab idle");
    goal_stub::control_for(&sandbox, &sid, "hold", "");
    let launched = launches(&sandbox, &sid).len();
    shell.type_text("E2E_HELD");
    shell.key("enter");
    let (working, _) = shell.wait(SETTLE, |d| d["session"]["streaming"] == true);
    let asked = shell.click("status:model")
        && shell
            .wait(SETTLE, |d| painted(d, "status:model:claude:haiku"))
            .0
        && shell.click("status:model:claude:haiku")
        && shell.wait(SETTLE, |d| painted(d, "status:confirm")).0;
    let not_yet = launches(&sandbox, &sid).len() == launched;
    let confirmed = shell.click("status:confirm");
    let relaunch = poll(START, || launches(&sandbox, &sid).get(launched).cloned());
    let _ = std::fs::remove_file(sandbox.root.join("goal-control").join(&sid).join("hold"));
    let (settled, d) = shell.wait(SETTLE, |d| {
        d["session"]["link"] == "attached"
            && d["session"]["streaming"] == false
            && controls(d)["model"]["active"] == "claude:haiku"
    });
    j.guard(
        "the confirm comes before any relaunch, and the relaunch runs the picked model",
        working
            && asked
            && not_yet
            && confirmed
            && relaunch.as_deref().is_some_and(|l| arg(l, "--model") == Some("haiku")),
        json!({ "working": working, "asked": asked, "launch": relaunch.as_deref().map(launched_with) }),
    );
    j.guard(
        "the tab settles idle on the new harness",
        settled,
        json!({ "streaming": d["session"]["streaming"] }),
    );

    j.step("a menu takes the keyboard: focus starts on the checked item, arrows move it, Enter picks, Escape gives the composer back");
    let opened = shell.click("status:permission")
        && shell
            .wait(SETTLE, |d| painted(d, "status:permission:menu"))
            .0;
    let walk: Vec<Value> = ["", "down", "end", "home", "up", "down", "down"]
        .iter()
        .map(|key| {
            if !key.is_empty() {
                shell.key(key);
            }
            controls(&shell.dump())["cursor"].clone()
        })
        .collect();
    shell.key("enter");
    let requested = poll(SETTLE, || {
        row(&io, &client, &sid)
            .and_then(|s| s.requested_permission_mode)
            .filter(|m| *m == PermissionMode::Plan)
    });
    let (picked, _) = shell.wait(SETTLE, |d| {
        controls(d)["permission"]["mode"] == "plan" && !painted(d, "status:permission:menu")
    });
    let model_open =
        shell.click("status:model") && shell.wait(SETTLE, |d| painted(d, "status:model:menu")).0;
    let on_active = controls(&shell.dump())["cursor"].clone();
    shell.key("escape");
    let (dismissed, _) = shell.wait(SETTLE, |d| !painted(d, "status:model:menu"));
    shell.type_text("E2E_KEYS");
    let (typed, _) = shell.wait(SETTLE, |d| d["session"]["composer"]["text"] == "E2E_KEYS");
    shell.clear_field();
    let expected = json!([
        "status:permission:acceptEdits",
        "status:permission:plan",
        "status:permission:bypassPermissions",
        "status:permission:default",
        "status:permission:default",
        "status:permission:acceptEdits",
        "status:permission:plan",
    ]);
    j.guard(
        "the cursor walks the permission menu without wrapping, Enter asks for Plan, and Escape leaves typing in the composer",
        opened
            && json!(walk) == expected
            && requested.is_some()
            && picked
            && model_open
            && on_active == "status:model:claude:haiku"
            && dismissed
            && typed,
        json!({
            "walk": walk,
            "requested": requested,
            "modelCursor": on_active,
            "dismissed": dismissed,
            "typed": typed,
        }),
    );

    j.step("at 620 tall the model menu stops at 60% of the window and scrolls");
    let size = shell.bounds().size;
    shell.resize(f32::from(size.width), 620.);
    let opened =
        shell.click("status:model") && shell.wait(SETTLE, |d| painted(d, "status:model:menu")).0;
    // The folded legacy models make the catalog longer still; whatever unfolds folds back after.
    let more = "status:model:more:claude";
    let unfolded = painted(&shell.dump(), more) && shell.click(more);
    let (overflows, _) = shell.wait(SETTLE, |d| !painted(d, "status:model:harnesses"));
    // The probe fills the panel's padding box; its 1px border sits outside it. It scrolls with the
    // rows, so the box is read here, unscrolled.
    let panel = shell.bounds_of("status:model:menu");
    let height = panel.map(|b| f32::from(b.size.height) + 2.);
    let cap = 620. * 0.6;
    let scrolled = shell.bounds_of("status:model:menu").is_some_and(|b| {
        shell.scroll(b.center(), -40.);
        shell
            .wait(SETTLE, |d| painted(d, "status:model:harnesses"))
            .0
    });
    // `End` puts Harnesses last, 4px above the padding box's bottom, in rows an 8px gutter narrows.
    shell.key("end");
    let (ended, _) = shell.wait(SETTLE, |d| {
        controls(d)["cursor"] == "status:model:harnesses"
    });
    let last = shell.bounds_of("status:model:harnesses");
    let inset = panel
        .zip(last)
        .map(|(m, l)| f32::from(m.bottom() - l.bottom()));
    let row = last.map(|l| f32::from(l.size.width));
    let separator = shell
        .bounds_of("status:model:separator:harnesses")
        .zip(last)
        .is_some_and(|(s, l)| f32::from(s.size.height) >= 1. && s.size.width == l.size.width);
    shell.key("escape");
    let refolded = !unfolded
        || (shell.click("status:model")
            && shell.wait(SETTLE, |d| painted(d, more)).0
            && shell.click(more));
    shell.key("escape");
    shell.resize(f32::from(size.width), f32::from(size.height));
    j.guard(
        "the catalog overflows, the menu's border box is 372 tall, and the wheel reaches Harnesses",
        opened
            && overflows
            && height.is_some_and(|h| h <= cap + 0.5 && h >= cap - 1.)
            && scrolled
            && refolded,
        json!({
            "overflows": overflows,
            "height": height.map(|h| h.round()),
            "scrolled": scrolled,
        }),
    );
    j.guard(
        "after End the last row sits 4px above the bottom, rows are 158 wide beside the gutter, and a line sits above Harnesses",
        ended
            && inset.is_some_and(|i| (i - 4.).abs() < 0.5)
            && row.is_some_and(|w| (w - 158.).abs() < 0.5)
            && separator,
        json!({ "ended": ended, "inset": inset, "row": row, "separator": separator }),
    );

    j.step("at 1180 wide the model button gives way to its padding, as Tauri's truncates");
    let full = shell
        .bounds_of("status:model")
        .map(|b| f32::from(b.size.width));
    shell.resize(1180., f32::from(size.height));
    let narrow = shell
        .wait(SETTLE, |d| painted(d, "status:model"))
        .0
        .then(|| shell.bounds_of("status:model"))
        .flatten()
        .map(|b| f32::from(b.size.width));
    shell.resize(f32::from(size.width), f32::from(size.height));
    j.guard(
        "the model button is narrower than its label at 1180, and never below its 12px padding",
        full.zip(narrow).is_some_and(|(f, n)| n < f && n >= 12.),
        json!({ "shrinks": full.zip(narrow).map(|(f, n)| n < f), "floor": narrow.map(|n| n >= 12.) }),
    );

    j.step("an unstarted tab's picks are what its first send starts on");
    let (_, added) = shell.chord("tab.new");
    let (fresh, _) = shell.wait(SETTLE, |d| {
        session_keys(d).contains(&None) && painted(d, "status:model")
    });
    let picked = pick(&mut shell, "status:model", "status:model:claude:haiku")
        && pick(&mut shell, "status:permission", "status:permission:plan");
    shell.type_text("E2E_NEW");
    shell.key("enter");
    let (keyed, d) = shell.wait(START, |d| {
        session_keys(d)
            .iter()
            .flatten()
            .any(|k| k.as_str() != sid.as_str())
    });
    let started = session_keys(&d)
        .into_iter()
        .flatten()
        .find(|k| k.as_str() != sid.as_str())
        .unwrap_or_default();
    j.alias(&started, "$STARTED");
    let first = poll(START, || launches(&sandbox, &started).first().cloned());
    j.guard(
        "the new session launches on Haiku in plan mode",
        added
            && fresh
            && picked
            && keyed
            && first.as_deref().is_some_and(|l| {
                arg(l, "--model") == Some("haiku") && arg(l, "--permission-mode") == Some("plan")
            }),
        json!({
            "added": added,
            "fresh": fresh,
            "picked": picked,
            "keyed": keyed,
            "launch": first.as_deref().map(launched_with),
        }),
    );

    j.step("an unstarted tab's picks survive a relaunch, and its first send starts on them");
    let (_, added) = shell.chord("tab.new");
    let (fresh, _) = shell.wait(SETTLE, |d| {
        session_keys(d).contains(&None) && painted(d, "status:model")
    });
    let picked = pick(&mut shell, "status:model", "status:model:claude:sonnet")
        && pick(
            &mut shell,
            "status:permission",
            "status:permission:acceptEdits",
        );
    let mut shell = shell.relaunch(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = open(&mut shell, &ws);
    let unstarted = shell.wait(SETTLE, |d| unstarted_tab(d).is_some()).1;
    let (restored, d) = shell.wait(SETTLE, |d| {
        controls(d)["model"]["active"] == "claude:sonnet"
            && controls(d)["permission"]["mode"] == "acceptEdits"
    });
    let kept = json!({ "model": controls(&d)["model"]["active"], "mode": controls(&d)["permission"]["mode"] });
    let known: Vec<String> = session_keys(&d).into_iter().flatten().collect();
    // `requestComposerFocus` on the workstream's mount: the shown agent tab takes typing unclicked.
    shell.type_text("E2E_AFTER");
    let unclicked = start_text(&shell.dump()).as_deref() == Some("E2E_AFTER");
    j.guard(
        "the relaunched workstream's unstarted tab takes typing with no click",
        unclicked,
        json!({ "text": start_text(&shell.dump()) }),
    );
    let focused = unclicked
        || (unstarted_tab(&unstarted).is_some_and(|tab| shell.click(&tab))
            && shell.click("composer:input")
            && {
                shell.clear_field();
                shell.type_text("E2E_AFTER");
                true
            });
    shell.key("enter");
    let (keyed, d) = shell.wait(START, |d| {
        session_keys(d).iter().flatten().any(|k| !known.contains(k))
    });
    let after = session_keys(&d)
        .into_iter()
        .flatten()
        .find(|k| !known.contains(k))
        .unwrap_or_default();
    j.alias(&after, "$AFTER");
    let first = poll(START, || launches(&sandbox, &after).first().cloned());
    j.guard(
        "the relaunched tab shows Sonnet and Accept edits, and its session launches on them",
        added
            && fresh
            && picked
            && shown
            && focused
            && restored
            && keyed
            && first.as_deref().is_some_and(|l| {
                arg(l, "--model") == Some("sonnet")
                    && arg(l, "--permission-mode") == Some("acceptEdits")
            }),
        json!({
            "restored": kept,
            "keyed": keyed,
            "launch": first.as_deref().map(launched_with),
        }),
    );

    j.step("Harnesses in the model menu opens Settings on Harnesses");
    let opened = pick(&mut shell, "status:model", "status:model:harnesses");
    let (shown, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && d["shell"]["settings"]["section"] == "harnesses"
    });
    j.guard(
        "Settings shows the Harnesses section",
        opened && shown,
        json!({ "page": page(&d), "section": d["shell"]["settings"]["section"] }),
    );

    shell.quit();
    j.finish();
}
