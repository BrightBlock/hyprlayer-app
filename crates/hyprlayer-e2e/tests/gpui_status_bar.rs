//! The status bar at every width the page can leave it: a long branch, its diff counts and a
//! chat tab's session controls never overlap each other or the server side, whatever the window,
//! the zoom or the docked aside. The branch truncates first; then the counts, the context meter
//! and the effort go, in that order. Against `goal_stub`'s claude. Needs `--features gpui`.

use std::time::{Duration, Instant};

use gpui::{Bounds, Pixels};
use hyprlayer_client::hosts::{Host, Target};
use hyprlayer_core::models::{HostStats, PtyAgentState};
use hyprlayer_core::{Harness, Stage, WorktreeMode};
use hyprlayer_desktop::appearance::TextSize;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::state::AsideWidth;
use hyprlayer_e2e::agent_stub::{
    appears, launch_log, launch_pty, set_engine, stage_pty_hook_claude,
};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, keystrokes, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const BRANCH: &str =
    "e2e/a-very-long-branch-name-that-cannot-fit-beside-the-session-controls-in-the-status-bar";
/// Left to right, as the bar lays them out.
const ITEMS: [&str; 8] = [
    "status-branch",
    "status-diff",
    "status:ctx",
    "status:permission",
    "status:model",
    "status:effort",
    "scripts-button",
    "status-sync",
];
/// The narrowest the branch may get: its icon and a few letters.
const BRANCH_MIN: f32 = 40.0;
/// The bar's side padding.
const PAD: f32 = 12.0;
const SLACK: f32 = 0.5;

/// A window in device px, zoom steps (each ×1.2), and the aside's drag.
struct Case {
    window: f32,
    zoom: u8,
    aside: f32,
}

const CASES: [Case; 8] = [
    Case {
        window: 1400.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 1400.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 1100.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 900.0,
        zoom: 0,
        aside: 700.0,
    },
    Case {
        window: 700.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 520.0,
        zoom: 0,
        aside: 420.0,
    },
    Case {
        window: 1320.0,
        zoom: 1,
        aside: 700.0,
    },
    Case {
        window: 1080.0,
        zoom: 1,
        aside: 700.0,
    },
];

fn left(b: Bounds<Pixels>) -> f32 {
    f32::from(b.left())
}

fn right(b: Bounds<Pixels>) -> f32 {
    f32::from(b.right())
}

fn synthetic_host_stats(cpu: f32, swap_gb: f64) -> HostStats {
    HostStats {
        load: Some([2.4, 2.0, 1.8]),
        cpus: 8,
        memory_used: 32.0e9,
        memory_total: 64.0e9,
        swap_used: swap_gb * 1.0e9,
        swap_total: 100.0e9,
        cpu_percent: Some(cpu),
        cpu_history: Some(vec![18.0, 24.0, 31.0, 42.0, 55.0, cpu]),
        memory_free: Some(16.0e9),
    }
}

async fn pty_reads(client: &RpcClient, terminal: &str, state: PtyAgentState) -> bool {
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        let listed = client.list_pty_agents(None).await.into_iter().flatten();
        if listed
            .into_iter()
            .any(|a| a.terminal_id == terminal && a.state == state)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn check_bar(shell: &mut Shell) -> (Vec<String>, bool, bool, Vec<Value>, f32) {
    let bar = shell.bounds_of("status-bar");
    let found: Vec<_> = ITEMS
        .iter()
        .filter_map(|id| shell.bounds_of(id).map(|b| (*id, b)))
        .collect();
    let shown: Vec<String> = found.iter().map(|(id, _)| (*id).to_string()).collect();
    let inside = bar.is_some_and(|bar| {
        found.iter().all(|(_, b)| {
            left(*b) >= left(bar) + PAD - SLACK && right(*b) <= right(bar) - PAD + SLACK
        })
    });
    let branch_w = found
        .iter()
        .find(|(id, _)| *id == "status-branch")
        .map_or(0.0, |(_, b)| f32::from(b.size.width));
    let overlaps: Vec<Value> = found
        .iter()
        .enumerate()
        .flat_map(|(i, a)| found[i + 1..].iter().map(move |b| (a, b)))
        .filter(|(a, b)| right(a.1) > left(b.1) + SLACK)
        .map(|(a, b)| json!([a.0, b.0]))
        .collect();
    (shown, inside, branch_w >= BRANCH_MIN, overlaps, branch_w)
}

#[test]
fn gpui_status_bar() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_status_bar", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["branch", BRANCH]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(j.call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Long branch".to_string(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: Some(BRANCH.to_string()),
                branch_prefix: None,
            },
        ))
        .expect("create_workstream");
    let ws = text(&created, "/item/id");
    let ws_branch = text(&created, "/git/branch");
    j.alias(&ws, "$WS");
    goal_stub::control(&sandbox, "usage", "180000 200000");
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_FIRST".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    let sid = session.id;
    j.alias(&sid, "$SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: sid.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    j.step("the session's tab shows the branch, the diff and the session controls in the bar");
    let shown = shell.open_session(&ws, &sid, SETTLE);
    let (all, _) = shell.wait(SETTLE, |d| ITEMS.iter().all(|id| painted(d, id)));
    j.guard(
        "at a roomy width every item of the bar paints",
        shown && all,
        json!({ "shown": shown, "painted": all }),
    );

    for case in CASES {
        j.step(&format!(
            "a {}px window at zoom step {} with the aside dragged to {}px",
            case.window, case.zoom, case.aside
        ));
        shell.resize(case.window, 860.0);
        // Set, not chorded: the session's composer holds the keyboard.
        shell.nav(|n, _, cx| {
            n.state.aside_width = AsideWidth::new(case.aside);
            n.set_appearance(|a| a.zoom = case.zoom, cx);
            cx.notify();
        });
        let (zoomed, _) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(case.zoom));
        shell.next_frames(1);
        let bar = shell.bounds_of("status-bar");
        let found: Vec<_> = ITEMS
            .iter()
            .filter_map(|id| shell.bounds_of(id).map(|b| (*id, b)))
            .collect();
        let shown: Vec<&str> = found.iter().map(|(id, _)| *id).collect();
        // The tracker clips to the window, so a row that ran off it shows as one that reaches the
        // bar's edge: everything must end inside the bar's right padding.
        let inside = bar.is_some_and(|bar| {
            found.iter().all(|(_, b)| {
                left(*b) >= left(bar) + PAD - SLACK && right(*b) <= right(bar) - PAD + SLACK
            })
        });
        let branch = found
            .iter()
            .find(|(id, _)| *id == "status-branch")
            .is_some_and(|(_, b)| f32::from(b.size.width) >= BRANCH_MIN);
        // Every pair, in bar order: an item may spill past more than its neighbour.
        let overlaps: Vec<Value> = found
            .iter()
            .enumerate()
            .flat_map(|(i, a)| found[i + 1..].iter().map(move |b| (a, b)))
            .filter(|(a, b)| right(a.1) > left(b.1) + SLACK)
            .map(|(a, b)| json!([a.0, b.0]))
            .collect();
        j.guard(
            "at the zoom asked for, the bar's items sit side by side inside it, the branch keeps \
             room to read, and the server side always shows",
            zoomed && overlaps.is_empty() && inside && branch && shown.contains(&"status-sync"),
            json!({
                "zoomed": zoomed,
                "shown": shown,
                "overlaps": overlaps,
                "inside": inside,
                "branchReadable": branch,
            }),
        );
    }

    j.step(
        "with server stats off, Larger text at 1440px and 1280px keeps main's status bar layout",
    );
    let mut larger_cases = Vec::new();
    for width in [1440.0_f32, 1280.0_f32] {
        shell.resize(width, 860.0);
        shell.nav(|n, _, cx| {
            n.state.aside_width = AsideWidth::new(420.0);
            n.set_toggles(|t| t.server_stats = false, cx);
            n.set_appearance(
                |a| {
                    a.zoom = 0;
                    a.text_size = TextSize::Larger;
                },
                cx,
            );
            cx.notify();
        });
        shell.next_frames(2);
        let (shown, inside, branch, overlaps, _) = check_bar(&mut shell);
        larger_cases.push(json!({
            "width": width,
            "shown": shown,
            "inside": inside,
            "branchReadable": branch,
            "overlaps": overlaps,
        }));
    }
    let larger_ok = larger_cases.iter().all(|c| {
        c["inside"] == json!(true)
            && c["branchReadable"] == json!(true)
            && c["overlaps"] == json!([])
            && c["shown"].as_array().is_some_and(|s| {
                s.contains(&json!("status-diff")) && s.contains(&json!("status:ctx"))
            })
    });
    j.guard(
        "with stats off, Larger text keeps diff and session controls identical to main",
        larger_ok,
        json!({ "cases": larger_cases }),
    );

    j.step("hovering the status bar branch shows its full name and clicking copies it");
    shell.resize(1100.0, 860.0);
    shell.nav(|n, _, cx| {
        n.set_appearance(
            |a| {
                a.zoom = 0;
                a.text_size = TextSize::Default;
            },
            cx,
        );
        n.state.sidebar_collapsed = false;
        n.set_toggles(|t| t.server_stats = false, cx);
        cx.notify();
    });
    shell.next_frames(2);
    let hover_off = shell.hover_tips("status-branch");
    let clicked_off = shell.click("status-branch");
    shell.next_frames(1);
    let d_copied = shell.dump();
    let copied_off = d_copied["effects"].as_array().is_some_and(|e| {
        e.iter()
            .any(|ev| ev == &json!({ "op": "copy", "text": ws_branch }))
    });
    let copied_tip_immediate = painted(&d_copied, "tooltip:Copied");
    shell.advance_clock(Duration::from_millis(1600));
    shell.next_frames(2);
    let copied_tip_cleared = !painted(&shell.dump(), "tooltip:Copied");
    let reset_tip_off = shell.hover_tips("status-branch");
    j.guard(
        "with stats off, hovering the branch shows the full name and clicking copies the full name with immediate Copied feedback that clears with the tick",
        clicked_off
            && hover_off.iter().any(|t| t == &ws_branch)
            && copied_off
            && copied_tip_immediate
            && copied_tip_cleared
            && reset_tip_off.iter().any(|t| t == &ws_branch),
        json!({
            "hoverHasFull": hover_off.iter().any(|t| t == &ws_branch),
            "copied": copied_off,
            "copiedImmediate": copied_tip_immediate,
            "copiedCleared": copied_tip_cleared,
            "resetTip": reset_tip_off.iter().any(|t| t == &ws_branch),
        }),
    );

    j.step(
        "with server stats on and a long branch, model never shrinks because of stats and branch keeps at least 120px while stats show",
    );
    shell.nav(|n, _, cx| {
        n.connection.update(cx, |c, cx| {
            c.set_target_for_test(
                Target::Remote(Host {
                    label: "prod-build-worker-east-01-ext".into(),
                    destination: "ops@build-east.example".into(),
                }),
                cx,
            );
        });
        cx.notify();
    });
    shell.set_visible(false);
    let mut long_branch_cases = Vec::new();
    for (width, collapse_sidebar) in [
        (1400.0_f32, false),
        (1280.0_f32, false),
        (1180.0_f32, false),
        (1000.0_f32, false),
        (740.0_f32, false),
        (520.0_f32, true),
        (480.0_f32, true),
    ] {
        shell.resize(width, 860.0);
        shell.nav(|n, _, cx| {
            n.state.aside_width = AsideWidth::new(420.0);
            n.state.sidebar_collapsed = collapse_sidebar;
            n.set_toggles(|t| t.server_stats = false, cx);
            cx.notify();
        });
        shell.next_frames(2);
        let (_, _, _, _, branch_off) = check_bar(&mut shell);
        let model_off = shell
            .bounds_of("status:model")
            .map_or(0.0, |b| f32::from(b.size.width));

        shell.nav(|n, _, cx| {
            n.set_toggles(|t| t.server_stats = true, cx);
            let query = n.services.host_stats.read(cx).query.clone();
            query.update(cx, |q, cx| q.set(synthetic_host_stats(48.0, 15.0), cx));
            cx.notify();
        });
        shell.next_frames(2);
        let d = shell.dump();
        let (shown, inside, branch_ok, overlaps, branch_on) = check_bar(&mut shell);
        let model_on = shell
            .bounds_of("status:model")
            .map_or(0.0, |b| f32::from(b.size.width));
        let cpu_shown = painted(&d, "stats-cpu");
        let branch_kept = if cpu_shown {
            branch_on >= 119.5
        } else {
            branch_on >= branch_off - SLACK
        };
        let stats_inside = shell.bounds_of("status-bar").is_some_and(|bar| {
            ["status", "status-stats", "stats-workstreams"]
                .iter()
                .filter_map(|id| shell.bounds_of(id))
                .all(|b| right(b) <= right(bar) - PAD + SLACK)
        });
        long_branch_cases.push(json!({
            "width": width,
            "sidebarCollapsed": collapse_sidebar,
            "inside": inside && stats_inside,
            "branchReadable": branch_ok,
            "branchKept": branch_kept,
            "modelKept": model_on >= model_off - SLACK,
            "overlaps": overlaps,
            "shown": shown,
        }));
    }
    let long_branch_ok = long_branch_cases.iter().all(|c| {
        c["inside"] == json!(true)
            && c["branchReadable"] == json!(true)
            && c["branchKept"] == json!(true)
            && c["modelKept"] == json!(true)
            && c["overlaps"] == json!([])
    });
    j.guard(
        "with stats on, model never shrinks because of stats, branch keeps >= 120px while stats show or matches stats off, and nothing spills past the edge",
        long_branch_ok,
        json!({ "cases": long_branch_cases }),
    );

    j.step(
        "the server stats agent count matches Home for an idle chat and for a working CLI agent",
    );
    shell.resize(1400.0, 860.0);
    shell.nav(|n, _, cx| {
        n.state.sidebar_collapsed = false;
        n.connection.update(cx, |c, cx| {
            c.set_target_for_test(Target::Own, cx);
        });
        cx.notify();
    });
    shell.next_frames(2);
    let d_idle = shell.dump();
    let idle_menu = shell.nav(|n, _, cx| n.server_popover.read(cx).counts_in(n, cx));
    let idle_bar = d_idle["shell"]["serverStats"]["agents"].as_u64();
    let idle_tip = d_idle["shell"]["serverStats"]["tooltip"]
        .as_str()
        .is_some_and(|t| t.contains("0 agents running"));
    let idle_ws = d_idle["shell"]["serverStats"]["workstreams"].as_u64();

    let pty_claude = stage_pty_hook_claude(&sandbox, env!("CARGO_BIN_EXE_pty_hook_claude"));
    io.handle()
        .block_on(set_engine(&mut j, &client, "claude-code", &pty_claude, &[]));
    let (cli_working, cli_term) = io.handle().block_on(async {
        let (launched, _events) = launch_pty(&client, &ws, "claude-code").await;
        let term = launched.terminal_id;
        appears(&launch_log(&sandbox, &term).join("hooks.log")).await;
        let idle = pty_reads(&client, &term, PtyAgentState::Idle).await;
        let wrote = client
            .terminal_write(term.clone(), keystrokes("hold\r"))
            .await
            .is_ok();
        let working = pty_reads(&client, &term, PtyAgentState::Working).await;
        (idle && wrote && working, term)
    });
    j.alias(&cli_term, "$CLI_AGENT");
    let (counted_cli, d_working) =
        shell.wait(SETTLE, |d| d["shell"]["serverStats"]["agents"] == json!(1));
    let working_menu = shell.nav(|n, _, cx| n.server_popover.read(cx).counts_in(n, cx));
    let working_tip = d_working["shell"]["serverStats"]["tooltip"]
        .as_str()
        .is_some_and(|t| t.contains("1 agent running"));
    shell.nav(|n, _, cx| n.go(hyprlayer_desktop::navigation::Route::Home, cx));
    let (home_ready, d_home) = shell.wait(SETTLE, |d| {
        d["shell"]["dashboard"]["home"]["pills"]["agentsLive"] == json!(1)
    });
    let home_text = d_home["shell"]["dashboard"]["home"]["status"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "an idle chat counts as 0 running agents and a working CLI agent counts as 1 across bar, tooltip, Server menu and Home",
        cli_working
            && counted_cli
            && idle_bar == Some(0)
            && idle_tip
            && idle_menu == (Some(0), Some(1))
            && idle_ws == Some(1)
            && d_working["shell"]["serverStats"]["agents"] == json!(1)
            && working_tip
            && working_menu == (Some(1), Some(1))
            && home_ready
            && home_text.contains("1 agent running"),
        json!({
            "idleBar": idle_bar,
            "idleTooltip": idle_tip,
            "idleMenu": idle_menu,
            "workingBar": d_working["shell"]["serverStats"]["agents"],
            "workingTooltip": working_tip,
            "workingMenu": working_menu,
            "homeAgentsLive": d_home["shell"]["dashboard"]["home"]["pills"]["agentsLive"],
            "homeStatus": home_text,
        }),
    );

    j.step(
        "as the bar narrows, stats give way whole in order (counts, swap, memory, CPU, server name) without flickering or cutting branch or model more than stats off",
    );
    let drop_branch = "hyprlayer/retry-failed-payments-28e6";
    sandbox.git(&repo, &["branch", drop_branch]);
    let drop_ws_created = io
        .handle()
        .block_on(j.call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Retry failed payments".to_string(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: Some(drop_branch.to_string()),
                branch_prefix: None,
            },
        ))
        .expect("create drop_branch workstream");
    let drop_ws = text(&drop_ws_created, "/item/id");
    let drop_branch_actual = text(&drop_ws_created, "/git/branch");
    j.alias(&drop_ws, "$WS_DROP");
    goal_stub::clear(&sandbox, "usage");
    let (drop_session, _, drop_stream, drop_events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            drop_ws.clone(),
            Stage::General,
            "E2E_DROP".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start drop session");
    let drop_sid = drop_session.id;
    j.alias(&drop_sid, "$S_DROP");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: drop_sid.clone(),
            },
        ))
        .expect("launch drop session");
    let _ = io.handle().block_on(client.cancel_stream(drop_stream));
    drop(drop_events);
    shell.nav(|n, _, cx| {
        n.go(
            hyprlayer_desktop::navigation::Route::Project {
                path: project.clone(),
                item: Some(drop_ws.clone()),
            },
            cx,
        );
        n.select_agent_tab(&drop_ws, &drop_sid, "Agent", cx);
        n.state.sidebar_collapsed = false;
        n.state.aside_width = AsideWidth::new(420.0);
        n.connection.update(cx, |c, cx| {
            c.set_target_for_test(
                Target::Remote(Host {
                    label: "amber-panda".into(),
                    destination: "ops@amber-panda.example".into(),
                }),
                cx,
            );
        });
        cx.notify();
    });
    let (drop_ready, _) = shell.wait(SETTLE, |d| painted(d, "status:model"));
    shell.resize(1400.0, 860.0);
    shell.nav(|n, _, cx| {
        n.set_toggles(|t| t.server_stats = false, cx);
        cx.notify();
    });
    shell.next_frames(2);
    let model_natural = shell
        .bounds_of("status:model")
        .map_or(0.0, |b| f32::from(b.size.width));
    let mut parity_cases = Vec::new();
    for width in [1400.0_f32, 1280.0, 1180.0, 1000.0, 860.0] {
        shell.resize(width, 860.0);
        shell.nav(|n, _, cx| {
            n.set_toggles(|t| t.server_stats = false, cx);
            cx.notify();
        });
        shell.next_frames(2);
        let d_off = shell.dump();
        let (_, inside_off, _, overlaps_off, branch_off) = check_bar(&mut shell);
        let model_off = shell
            .bounds_of("status:model")
            .map_or(0.0, |b| f32::from(b.size.width));

        shell.nav(|n, _, cx| {
            n.set_toggles(|t| t.server_stats = true, cx);
            let query = n.services.host_stats.read(cx).query.clone();
            query.update(cx, |q, cx| q.set(synthetic_host_stats(48.0, 15.0), cx));
            cx.notify();
        });
        shell.next_frames(2);
        let d = shell.dump();
        let (_, inside, _, overlaps, branch_on) = check_bar(&mut shell);
        let model_on = shell
            .bounds_of("status:model")
            .map_or(0.0, |b| f32::from(b.size.width));
        let cpu_shown = painted(&d, "stats-cpu");
        let branch_kept = if cpu_shown {
            branch_on >= 119.5
        } else {
            branch_on >= branch_off - SLACK
        };
        let tip = d["shell"]["serverStats"]["tooltip"]
            .as_str()
            .unwrap_or_default();
        let tooltip_full = tip.contains("amber-panda")
            && tip.contains("CPU ")
            && tip.contains("Memory ")
            && tip.contains("Swap ")
            && tip.contains("running")
            && tip.contains("workstream");
        parity_cases.push(json!({
            "width": width,
            "inside": inside && inside_off,
            "overlaps": if !overlaps.is_empty() { overlaps } else { overlaps_off },
            "branchKept": branch_kept,
            "modelKept": model_on >= model_off - SLACK,
            "modelOffWhole": model_off >= model_natural - SLACK,
            "modelOnWhole": model_on >= model_natural - SLACK,
            "offLabelShown": d_off["shell"]["serverStats"]["labelShown"],
            "offNameShown": d_off["shell"]["serverStats"]["labelNameShown"],
            "onLabelShown": d["shell"]["serverStats"]["labelShown"],
            "onNameShown": d["shell"]["serverStats"]["labelNameShown"],
            "tooltipFull": tooltip_full,
        }));
    }
    let hover_on = shell.hover_tips("status-branch");
    let clicked_on = shell.click("status-branch");
    shell.next_frames(1);
    let d_copied_on = shell.dump();
    let copied_on = d_copied_on["effects"].as_array().is_some_and(|e| {
        e.iter()
            .any(|ev| ev == &json!({ "op": "copy", "text": drop_branch_actual }))
    });
    let copied_tip_on = painted(&d_copied_on, "tooltip:Copied");
    shell.advance_clock(Duration::from_millis(1600));
    shell.next_frames(2);
    let mut off_label_order: Vec<[bool; 2]> = Vec::new();
    shell.resize(1270.0, 860.0);
    shell.nav(|n, _, cx| {
        n.state.sidebar_collapsed = false;
        n.set_toggles(|t| t.server_stats = false, cx);
        cx.notify();
    });
    shell.next_frames(2);
    let mut w_off = 1270;
    while w_off >= 820 {
        shell.resize(w_off as f32, 860.0);
        shell.next_frames(2);
        let d = shell.dump();
        let state = [
            d["shell"]["serverStats"]["labelShown"] == json!(true),
            d["shell"]["serverStats"]["labelNameShown"] == json!(true),
        ];
        if off_label_order.last() != Some(&state) {
            off_label_order.push(state);
        }
        w_off -= 4;
    }
    shell.resize(1270.0, 860.0);
    shell.nav(|n, _, cx| {
        n.state.sidebar_collapsed = false;
        n.connection.update(cx, |c, cx| {
            c.set_target_for_test(
                Target::Remote(Host {
                    label: "amber".into(),
                    destination: "ops@amber.example".into(),
                }),
                cx,
            );
        });
        n.set_toggles(|t| t.server_stats = true, cx);
        let query = n.services.host_stats.read(cx).query.clone();
        query.update(cx, |q, cx| q.set(synthetic_host_stats(48.0, 15.0), cx));
        cx.notify();
    });
    shell.next_frames(2);
    let mut order: Vec<[bool; 5]> = Vec::new();
    let mut memory_drop_width: Option<f32> = None;
    let mut w = 1270;
    while w >= 940 {
        shell.resize(w as f32, 860.0);
        shell.next_frames(2);
        let d = shell.dump();
        let state = [
            painted(&d, "stats-workstreams") || painted(&d, "stats-agents"),
            painted(&d, "stats-swap"),
            painted(&d, "stats-memory"),
            painted(&d, "stats-cpu"),
            d["shell"]["serverStats"]["labelNameShown"] == json!(true),
        ];
        if order.last() != Some(&state) {
            if memory_drop_width.is_none() && order.last().is_some_and(|prev| prev[2]) && !state[2]
            {
                memory_drop_width = Some(w as f32);
            }
            order.push(state);
        }
        w -= 4;
    }
    let expected_order = vec![
        [true, true, true, true, true],
        [false, true, true, true, true],
        [false, false, true, true, true],
        [false, false, false, true, true],
        [false, false, false, false, true],
        [false, false, false, false, false],
    ];
    let expected_off_label_order = vec![[true, true], [true, false], [false, false]];
    let no_flicker = memory_drop_width.is_some_and(|edge| {
        let mut stayed_off = true;
        for delta in [0.0_f32, 3.0, 0.0, 3.0, 0.0] {
            shell.resize(edge + delta, 860.0);
            shell.next_frames(2);
            if painted(&shell.dump(), "stats-memory") {
                stayed_off = false;
            }
        }
        stayed_off
    });
    let at_1000 = &parity_cases[3];
    let at_860 = &parity_cases[4];
    let parity_ok = drop_ready
        && parity_cases.iter().all(|c| {
            c["inside"] == json!(true)
                && c["overlaps"] == json!([])
                && c["branchKept"] == json!(true)
                && c["modelKept"] == json!(true)
                && c["modelOffWhole"] == json!(true)
                && c["modelOnWhole"] == json!(true)
                && c["tooltipFull"] == json!(true)
        })
        && at_1000["offNameShown"] == json!(false)
        && at_1000["onNameShown"] == json!(false)
        && at_860["offLabelShown"] == json!(false)
        && at_860["onLabelShown"] == json!(false)
        && off_label_order == expected_off_label_order
        && clicked_on
        && hover_on.iter().any(|t| t == &drop_branch_actual)
        && copied_on
        && copied_tip_on
        && order == expected_order
        && no_flicker;
    j.guard(
        "server name and label yield before the model shrinks (stats on and off), meters drop whole in order, branch hover/copy works with immediate Copied feedback, tooltip stays full, and dragging across an edge does not flicker",
        parity_ok,
        json!({
            "cases": parity_cases,
            "offLabelOrder": off_label_order,
            "order": order,
            "noFlicker": no_flicker,
            "branchHoverOn": hover_on.iter().any(|t| t == &drop_branch_actual),
            "branchCopiedOn": copied_on,
            "branchCopiedImmediateOn": copied_tip_on,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
