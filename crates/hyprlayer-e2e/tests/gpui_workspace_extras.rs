//! Workspace extras against the real server: Remote Control's three tooltips, the Lead split's
//! live resize and clamp, the session badges' tooltips, the scripts dock's tooltips, ⌘⇧B from a
//! focused dock shell, the dock strip's start after a move, and an
//! archived workstream's dock view going.
//! Needs `--features gpui`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Focusable as _, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, point, px,
};
use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_desktop::features::session::model as session_model;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{McpDriver, agent_env, env_var, set_level, tool_text};
use hyprlayer_e2e::desktop::{Shell, draw_requested_frames, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::rpc::WatchedSession;

const SETTLE: Duration = Duration::from_secs(30);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);
/// `goal_claude`'s Remote Control link.
const REMOTE_URL: &str = "https://claude.ai/code/session_e2e_lead";

fn lead(dump: &Value) -> &Value {
    &dump["shell"]["lead"]
}

fn scripts(dump: &Value) -> &Value {
    &dump["shell"]["scripts"]
}

fn aside_hidden(dump: &Value) -> bool {
    dump["shell"]["aside"]["hidden"] == json!(true)
}

/// The tooltip copy painted now.
fn tips(dump: &Value) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str()?.strip_prefix("tooltip:").map(str::to_string))
        .collect()
}

/// Hovers `id` past the tooltip delay, from a spot that shows none, and reads the tooltips then.
fn hover_tips(shell: &mut Shell, id: &str) -> Vec<String> {
    shell.move_to(point(px(600.0), px(300.0)));
    shell
        .cx
        .executor()
        .advance_clock(Duration::from_millis(400));
    shell.cx.run_until_parked();
    let Some(at) = shell.bounds_of(id).map(|b| b.center()) else {
        return Vec::new();
    };
    shell.move_to(at);
    shell
        .cx
        .executor()
        .advance_clock(Duration::from_millis(700));
    shell.cx.run_until_parked();
    tips(&shell.dump())
}

fn event(shell: &mut Shell, input: PlatformInput) {
    shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            window.dispatch_event(input, cx);
        })
        .expect("the window is open");
    shell.cx.run_until_parked();
}

/// Presses on `id` and moves `dx` sideways, nudging first so GPUI starts a drag, without releasing.
fn hold_drag(shell: &mut Shell, id: &str, dx: f32) -> Option<Point<Pixels>> {
    let from = shell.bounds_of(id)?.center();
    let button = MouseButton::Left;
    event(
        shell,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
    );
    let to = point(from.x + px(dx), from.y);
    for position in [point(from.x + px(dx.signum() * 4.0), from.y), to] {
        event(
            shell,
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(button),
                modifiers: Modifiers::default(),
            }),
        );
    }
    Some(to)
}

fn release(shell: &mut Shell, at: Point<Pixels>) {
    event(
        shell,
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
        }),
    );
}

fn active_tab(shell: &mut Shell) -> Option<Bounds<Pixels>> {
    let n = scripts(&shell.dump())["dock"]["tab"]["terminal"].as_u64()?;
    shell.bounds_of(&format!("scripts-dock:tab:terminal:{n}"))
}

fn width(shell: &mut Shell, id: &str) -> f32 {
    shell.bounds_of(id).map_or(0.0, |b| f32::from(b.size.width))
}

#[test]
fn gpui_workspace_extras() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_workspace_extras", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    j.alias(&project, "$PROJECT");
    // The Lead spawns a child below.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                setup: String::new(),
                run: "echo up".into(),
                archive: String::new(),
                check: None,
            },
        ))
        .expect("set_scripts");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 900.0);

    j.step("Remote Control's toggle names its state while the Lead is not running");
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock-remote"));
    let off = hover_tips(&mut shell, "lead-dock-remote");
    shell.click("lead-dock-remote");
    let (on, _) = shell.wait(SETTLE, |d| lead(d)["remoteControl"] == json!(true));
    let waiting = hover_tips(&mut shell, "lead-dock-remote");
    j.guard(
        "off, then on with no link yet, with the expected status copy",
        docked
            && on
            && off == ["Turn on Remote Control to reach this Lead from the Claude app"]
            && waiting
                == ["Remote Control is on. The Claude app link appears when the Lead is running. Click to turn it off."],
        json!({ "off": off, "waiting": waiting }),
    );

    j.step("with the Lead running and its link in, the toggle says how to turn it off");
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_LEAD");
    shell.key("enter");
    let (started, d) = shell.wait(LEAD_START, |d| lead(d)["session"].is_string());
    let session = text(lead(&d), "/session");
    let (linked, _) = shell.wait(SETTLE, |d| {
        lead(d)["remoteUrl"] == json!(REMOTE_URL)
            && lead(d)["dock"] == json!("open")
            && painted(d, "lead-dock-panel-remote")
    });
    let live = hover_tips(&mut shell, "lead-dock-panel-remote");
    j.guard(
        "the open dock's toggle reads on, with no link wording",
        started && linked && live == ["Remote Control is on. Click to turn it off."],
        json!({ "live": live }),
    );

    j.step("the splitter resizes the Lead panel live and saves on release, as useDraggedSize does");
    shell.wait(SETTLE, |d| painted(d, "lead-panel-edge"));
    let before = lead(&shell.dump())["width"].as_f64().unwrap_or_default() as f32;
    let held = hold_drag(&mut shell, "lead-panel-edge", -60.0);
    let held_saved = lead(&shell.dump())["width"].as_f64().unwrap_or_default() as f32;
    let held_shown = width(&mut shell, "lead-panel");
    if let Some(at) = held {
        release(&mut shell, at);
    }
    let (saved, d) = shell.wait(SETTLE, |d| {
        lead(d)["width"].as_f64() == Some(f64::from(before + 60.0))
    });
    j.guard(
        "while held the panel follows the pointer and nothing is saved; the release saves it",
        // The tracked box sits inside the panel's 1px left border.
        held.is_some() && held_saved == before && (held_shown + 1.0 - (before + 60.0)).abs() < 0.5 && saved,
        json!({ "before": before, "heldSaved": held_saved, "heldShown": held_shown.round(), "after": lead(&d)["width"] }),
    );

    j.step("a narrower window keeps the chat at 360 at least");
    let widest = hold_drag(&mut shell, "lead-panel-edge", -400.0);
    if let Some(at) = widest {
        release(&mut shell, at);
    }
    let (wide, _) = shell.wait(SETTLE, |d| lead(d)["width"] == json!(560.0));
    shell.resize(1180.0, 900.0);
    let (_, _) = shell.wait(Duration::from_millis(500), |_| false);
    let (row, panel) = (
        width(&mut shell, "lead-dock-split"),
        width(&mut shell, "lead-panel"),
    );
    j.guard(
        "the panel gives way so the chat beside it keeps 360",
        wide && panel >= 240.0 && row - panel >= 359.0,
        json!({ "chatKeeps360": row - panel >= 359.0, "panelAtLeast240": panel >= 240.0 }),
    );
    shell.resize(1440.0, 900.0);

    j.step("a session the Lead spawned names it on hover, and so does the presence badge");
    let ws = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Spawned").await;
        text(&view, "/item/id")
    });
    j.alias(&ws, "$WS");
    let child = io.handle().block_on(async {
        let token = || !env_var(&agent_env(&sandbox, &session), "HYPRLAYER_AGENT_TOKEN").is_empty();
        eventually(SETTLE, token).await;
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        mcp.initialize("2025-06-18").await;
        let args = json!({ "prompt": "E2E_CHILD", "title": "Child", "workstream_id": ws });
        let spawned = mcp.call("spawn_agent", args).await;
        let spawned: Value = serde_json::from_str(&tool_text(&spawned)).unwrap_or_default();
        text(&spawned, "/sessionId")
    });
    j.alias(&child, "$CHILD");
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| lead(d)["dock"] == json!("closed"));
    let ws_row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    shell.wait(SETTLE, |d| painted(d, "status-sessions"));
    shell.click("status-sessions");
    let session_row = format!("sessions:{child}");
    shell.wait(SETTLE, |d| painted(d, &session_row));
    shell.click(&session_row);
    let badge = |d: &Value, kind: &str| format!("badge-{kind}:{}", d["extras"]["badges"]["pane"]);
    let (badged, d) = shell.wait(SETTLE, |d| {
        d["extras"]["badges"]["spawnedBy"].is_string() && painted(d, &badge(d, "spawned-by"))
    });
    let from = d["extras"]["badges"]["spawnedBy"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let spawned_tip = hover_tips(&mut shell, &badge(&d, "spawned-by"));
    let other = io.handle().block_on(async {
        let other = server.connect().await;
        other
            .announce_client("e2e-other".into(), "device-other".into(), Vec::new())
            .await
            .expect("announce_client");
        other
            .watch_sessions(vec![WatchedSession {
                session_id: child.clone(),
                rev: 0,
            }])
            .await
            .expect("watch_sessions");
        other
    });
    let (present, d) = shell.wait(SETTLE, |d| {
        d["extras"]["badges"]["presence"] == json!(2) && painted(d, &badge(d, "presence"))
    });
    let presence_tip = hover_tips(&mut shell, &badge(&d, "presence"));
    // This desktop's device is the host's name; the report names it by role.
    let device = (presence_tip.first().into_iter())
        .flat_map(|t| t.split(", "))
        .find(|d| *d != "device-other")
        .unwrap_or_default()
        .to_string();
    j.alias(&device, "$DEVICE");
    j.guard(
        "Spawned by names the parent, and presence lists every viewing device",
        badged
            && present
            && spawned_tip == [format!("Spawned by {from}")]
            && presence_tip.len() == 1
            && presence_tip[0].split(", ").count() == 2
            && presence_tip[0].split(", ").any(|d| d == "device-other"),
        json!({
            "spawned": spawned_tip == [format!("Spawned by {from}")],
            "present": present,
            "tips": presence_tip,
        }),
    );

    j.step(
        "a watch reply the server read before another device joined does not take it off the badge",
    );
    let presence = |d: &Value| d["extras"]["badges"]["presence"].clone();
    let desktop = shell.desktop.clone();
    let held = || session_model::WATCH_REPLIES_HELD.load(Ordering::Relaxed);
    let before = held();
    session_model::HOLD_WATCH_REPLIES.store(true, Ordering::Relaxed);
    shell
        .cx
        .update(|cx| desktop.update(cx, |d, cx| d.watch.update(cx, |w, _| w.schedule())));
    let (parked, _) = shell.wait(SETTLE, |_| held() > before);
    let third = io.handle().block_on(async {
        let third = server.connect().await;
        third
            .announce_client("e2e-third".into(), "device-third".into(), Vec::new())
            .await
            .expect("announce_client");
        third
            .watch_sessions(vec![WatchedSession {
                session_id: child.clone(),
                rev: 0,
            }])
            .await
            .expect("watch_sessions");
        third
    });
    let (joined, _) = shell.wait(SETTLE, |d| presence(d) == json!(3));
    session_model::HOLD_WATCH_REPLIES.store(false, Ordering::Relaxed);
    // The held reply lands within milliseconds; a badge that drops does so well inside this.
    let (dropped, d) = shell.wait(Duration::from_secs(3), |d| presence(d) != json!(3));
    j.guard(
        "the badge keeps the third device once the older reply lands",
        parked && joined && !dropped,
        json!({ "parked": parked, "joined": joined, "after": presence(&d) }),
    );
    drop(third);
    drop(other);

    j.step("a session spawned into an open workstream takes its title in its tab");
    let second = io.handle().block_on(async {
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &session), false);
        mcp.initialize("2025-06-18").await;
        let args = json!({ "prompt": "E2E_CHILD", "title": "Second child", "workstream_id": ws });
        let spawned = mcp.call("spawn_agent", args).await;
        let spawned: Value = serde_json::from_str(&tool_text(&spawned)).unwrap_or_default();
        text(&spawned, "/sessionId")
    });
    j.alias(&second, "$SECOND");
    let title = |d: &Value| {
        (d["shell"]["tabs"]["panes"].as_array().into_iter().flatten())
            .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
            .find(|t| t["key"] == json!(second))
            .map(|t| t["title"].clone())
    };
    let (named, d) = shell.wait(SETTLE, |d| title(d) == Some(json!("Second child")));
    j.guard(
        "its background tab reads the title the spawn gave it, not Agent",
        named,
        json!({ "title": title(&d) }),
    );

    j.step(
        "the scripts dock's buttons carry the expected titles, docked at the bottom and on the right",
    );
    shell.chord("terminal.open");
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "scripts-dock:minimize"));
    let bottom: Vec<(&str, Vec<String>)> = [
        "scripts-dock:minimize",
        "scripts-dock:position",
        "scripts-dock:new-terminal",
        "scripts-dock:clear",
        "scripts-dock:run",
        "scripts-dock:options",
    ]
    .into_iter()
    .map(|id| (id, hover_tips(&mut shell, id)))
    .collect();
    let want_bottom: [(&str, &[&str]); 6] = [
        ("scripts-dock:minimize", &["Minimize to sidebar"]),
        ("scripts-dock:position", &["Dock to right sidebar"]),
        ("scripts-dock:new-terminal", &["New terminal"]),
        ("scripts-dock:clear", &[]),
        ("scripts-dock:run", &[]),
        ("scripts-dock:options", &["Script options"]),
    ];
    let bottom_ok = opened
        && bottom
            .iter()
            .zip(want_bottom)
            .all(|((_, got), (_, want))| got == want);
    shell.click("scripts-dock:run");
    let (ran, _) = shell.wait(SETTLE, |d| {
        scripts(d)["dock"]["tab"] == json!("run")
            && scripts(d)["dock"]["running"] == json!(false)
            && !scripts(d)["dock"]["view"]["exited"].is_null()
    });
    let clear = hover_tips(&mut shell, "scripts-dock:clear");
    shell.click("scripts-dock:position");
    let (right, _) = shell.wait(SETTLE, |d| scripts(d)["position"] == json!("right"));
    let position = hover_tips(&mut shell, "scripts-dock:position");
    let collapse = hover_tips(&mut shell, "scripts-dock:minimize");
    let compact = hover_tips(&mut shell, "scripts-dock:run");
    shell.click("scripts-dock:tab:setup");
    shell.wait(SETTLE, |d| scripts(d)["dock"]["tab"] == json!("setup"));
    let unset = hover_tips(&mut shell, "scripts-dock:run");
    shell.click("scripts-dock:minimize");
    shell.wait(SETTLE, |d| scripts(d)["dock"]["fold"] == json!("collapsed"));
    let expand = hover_tips(&mut shell, "scripts-dock:minimize");
    shell.click("scripts-dock:minimize");
    shell.wait(SETTLE, |d| scripts(d)["dock"]["fold"] == json!("expanded"));
    let run_titled =
        compact.len() == 1 && compact[0].starts_with("Run (") && compact[0].ends_with(')');
    j.guard(
        "minimize, position, new terminal, clear, Run and options carry the expected labels",
        bottom_ok
            && ran
            && clear == ["Clear output"]
            && right
            && position == ["Dock to bottom"]
            && collapse == ["Collapse"]
            && run_titled
            && unset == ["No script configured. Use Configure to add one"]
            && expand == ["Expand"],
        json!({
            "bottom": bottom.iter().map(|(id, t)| json!({ "id": id, "tips": t })).collect::<Vec<_>>(),
            "afterRun": { "clear": clear },
            "right": { "position": position, "minimize": collapse, "runIsLabelAndKey": run_titled, "unset": unset, "folded": expand },
        }),
    );

    j.step("⌘⇧B from the right dock's focused shell hides the aside and leaves the chords working");
    shell.click("scripts-dock:new-terminal");
    shell.wait(SETTLE, |d| scripts(d)["dock"]["tab"]["terminal"].is_u64());
    let (shown, _) = shell.wait(SETTLE, |d| !aside_hidden(d));
    shell.chord("view.toggleChangesSidebar");
    let (hid, _) = shell.wait(SETTLE, aside_hidden);
    shell.chord("view.toggleChangesSidebar");
    let (back, _) = shell.wait(Duration::from_secs(5), |d| !aside_hidden(d));
    j.guard(
        "the first chord hides the aside, and the next one shows it again",
        shown && hid && back,
        json!({ "hid": hid, "back": back }),
    );

    j.step("at 1180 wide a terminal opened in the dock shows its whole tab, clear of the strip's arrows");
    shell.click("scripts-dock:position");
    let (roomy, _) = shell.wait(SETTLE, |d| scripts(d)["position"] == json!("bottom"));
    let whole = active_tab(&mut shell).map_or(0.0, |pill| f32::from(pill.size.width));
    shell.click("scripts-dock:position");
    shell.wait(SETTLE, |d| scripts(d)["position"] == json!("right"));
    shell.resize(1180.0, 900.0);
    let active_shows = |shell: &mut Shell| {
        let pill = active_tab(shell);
        let arrows =
            ["scripts-dock:tabs-left", "scripts-dock:tabs-right"].map(|id| shell.bounds_of(id));
        pill.is_some_and(|pill| {
            f32::from(pill.size.width) >= whole - 0.5
                && arrows
                    .iter()
                    .flatten()
                    .all(|arrow| !arrow.intersects(&pill))
        })
    };
    let resized = active_shows(&mut shell);
    shell.click("scripts-dock:new-terminal");
    shell.wait(SETTLE, |d| {
        scripts(d)["dock"]["shells"].as_array().map_or(0, Vec::len) == 2
    });
    let opened = active_shows(&mut shell);
    j.guard(
        "the shell's tab is as wide as with room to spare once the window narrows, and so is the next one's",
        roomy && whole > 0.0 && resized && opened,
        json!({ "measured": roomy && whole > 0.0, "afterResize": resized, "afterOpen": opened }),
    );

    j.step("a dock that moves keeps its active tab in view, even one scrolled away before");
    let shells = |d: &Value| scripts(d)["dock"]["shells"].as_array().map_or(0, Vec::len);
    let before = shells(&shell.dump());
    for _ in 0..4 {
        shell.click("scripts-dock:new-terminal");
    }
    let (over, _) = shell.wait(SETTLE, |d| {
        shells(d) == before + 4 && painted(d, "scripts-dock:tabs-left")
    });
    shell.click("scripts-dock:tabs-left");
    let (scrolled, _) = shell.wait(SETTLE, |d| painted(d, "scripts-dock:tabs-right"));
    let away = !active_shows(&mut shell);
    shell.click("scripts-dock:position");
    let (moved, _) = shell.wait(SETTLE, |d| {
        scripts(d)["position"] == json!("bottom")
            && (scripts(d)["dock"]["tab"]["terminal"].as_u64())
                .is_some_and(|n| painted(d, &format!("scripts-dock:tab:terminal:{n}")))
    });
    let kept = active_shows(&mut shell);
    j.guard(
        "at the bottom the strip shows the last terminal's tab, clear of its arrows",
        over && scrolled && away && moved && kept,
        json!({ "overflowed": over, "scrolledAway": scrolled && away, "kept": kept }),
    );
    for _ in 0..20 {
        if !painted(&shell.dump(), "scripts-dock:tabs-left") {
            break;
        }
        shell.click("scripts-dock:tabs-left");
        draw_requested_frames(&mut shell.cx);
        draw_requested_frames(&mut shell.cx);
    }
    shell.wait(SETTLE, |d| !painted(d, "scripts-dock:tabs-left"));
    shell.click("scripts-dock:tab:run");
    let (picked, d) = shell.wait(SETTLE, |d| scripts(d)["dock"]["tab"] == json!("run"));
    j.guard(
        "a click on the Run tab picks it rather than scrolling the strip",
        picked,
        json!({ "tab": scripts(&d)["dock"]["tab"] }),
    );
    shell.click("scripts-dock:position");
    shell.wait(SETTLE, |d| scripts(d)["position"] == json!("right"));
    shell.resize(1440.0, 900.0);

    j.step("archiving the workstream drops its dock view");
    let (kept, _) = shell.wait(SETTLE, |d| {
        scripts(d)["views"]
            .as_array()
            .is_some_and(|v| v.contains(&json!(ws)))
    });
    io.handle().block_on(async {
        j.call(
            &client,
            Request::ArchiveWorkstream {
                id: ws.clone(),
                skip_scripts: true,
            },
        )
        .await
        .expect("archive_workstream");
    });
    let (dropped, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"].is_null()
            && scripts(d)["views"]
                .as_array()
                .is_some_and(|v| !v.contains(&json!(ws)))
    });
    j.guard(
        "the view is held while the workstream is live, and gone once it is archived",
        kept && dropped,
        json!({ "views": scripts(&d)["views"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
