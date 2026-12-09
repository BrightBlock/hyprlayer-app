use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui::{AppContext as _, Entity, Modifiers, MouseButton, VisualTestContext};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::paths::AppPaths;
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary, ProjectView};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{Harness, HostStats, LeadView, PtyAgent, PtyAgentState, Stage};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::theme;
use hyprlayer_ui::track::Tracker;
use serde_json::json;

use super::{Navigation, Route};
use crate::appearance::{self, ThemeMode};
use crate::config::Config;
use crate::connection::Connection;
use crate::events::Topic;
use crate::features::lead::phase::{DockEvent, DockPhase};
use crate::features::settings::store::Settings;
use crate::features::statusbar::Menu;
use crate::io::Io;
use crate::query::{fetch, Query};
use crate::services::Services;
use crate::state::ClientState;
use crate::tabs::tree::{AttachedDoc, TabSpec, SESSION};
use crate::update::Updates;

struct ShellHarness {
    nav: Entity<Navigation>,
    workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    leads: Entity<Query<(), Vec<LeadView>>>,
}

fn sample_project(path: &str, name: &str) -> ProjectView {
    serde_json::from_value(json!({
        "path": path,
        "mapped_name": name,
        "thoughts_project": name,
        "profile": null,
        "backend_kind": "git",
        "exists_on_disk": true,
        "origin_url": null,
        "source": "disk",
    }))
    .expect("project view json")
}

fn sample_workstream(
    project: &str,
    id: &str,
    title: &str,
    stage: Stage,
    pr_number: Option<u32>,
    parent_workstream_id: Option<&str>,
) -> WorkstreamView {
    serde_json::from_value(json!({
        "item": {
            "id": id,
            "projectPath": project,
            "title": title,
            "slug": id,
            "branch": format!("feat/{id}"),
            "worktreePath": format!("{project}/.wt/{id}"),
            "baseBranch": "main",
            "worktreeMode": "isolated",
            "stage": stage.as_str(),
            "status": "active",
            "prNumber": pr_number,
            "parentWorkstreamId": parent_workstream_id,
            "createdAt": 1_760_000_000_000.0,
            "updatedAt": 1_760_000_000_000.0,
            "archivedAt": null,
        },
        "git": {
            "exists": true,
            "branch": format!("feat/{id}"),
            "dirty": 0,
            "additions": 0,
            "deletions": 0,
            "untracked": 0,
            "base": { "ahead": 0, "behind": 0 },
            "upstream": null,
            "unpushed": 0,
            "thoughts": "ok",
            "unreadable": null,
        },
        "seed": null,
        "setup_refused": null,
    }))
    .expect("workstream view json")
}

fn sample_pty(workstream_id: &str, terminal_id: &str, engine_id: &str) -> PtyAgent {
    PtyAgent {
        terminal_id: terminal_id.into(),
        workstream_id: workstream_id.into(),
        engine_id: engine_id.into(),
        state: PtyAgentState::Working,
        hooked: true,
        title: Some(format!("{engine_id} agent")),
        provider_session_id: None,
        activity: None,
        last_reply: None,
        spawned_by: None,
        status: Default::default(),
    }
}

fn sample_lead(project: &str) -> LeadView {
    LeadView {
        project_path: project.into(),
        harness: Harness::Claude,
        workstream_id: Some("ws-lead".into()),
        session_id: Some("sess-lead".into()),
        session_harness: Some(Harness::Claude),
        replaced: Vec::new(),
        driving: Vec::new(),
        live_children: 0,
        project_rules: None,
        remote_control: false,
        remote_control_url: None,
        summary: None,
    }
}

fn sample_host_stats(cpu: f32, mem_used: f64) -> HostStats {
    HostStats {
        load: Some([0.5, 0.4, 0.3]),
        cpus: 8,
        memory_used: mem_used,
        memory_total: 16.0 * 1024.0 * 1024.0 * 1024.0,
        swap_used: 0.0,
        swap_total: 0.0,
        cpu_percent: Some(cpu),
        cpu_history: Some(vec![cpu]),
        memory_free: Some(8.0 * 1024.0 * 1024.0 * 1024.0),
    }
}

fn setup_shell(
    projects_data: Vec<ProjectView>,
    workstreams_data: Vec<WorkstreamView>,
    pty_agents: Vec<PtyAgent>,
    leads_data: Vec<LeadView>,
    cx: &mut gpui::TestAppContext,
) -> (ShellHarness, &mut VisualTestContext) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hl-nav-shell-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let paths = AppPaths {
        config: dir.join("config"),
        data: dir.join("data"),
        log: dir.join("logs"),
    };
    let config = Config::new("test".into(), paths.clone(), None).expect("config");
    let io = Io::start();
    cx.update(crate::shell::init);
    let look = appearance::look(ThemeMode::Dark, theme::Mode::Dark, None);
    cx.update(|cx| theme::install(look.mode, look.tokens, cx));

    let mut harness_slot = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let host_id = config.target.profile_id();
        let store = ClientState::load(&paths.config, &host_id, io.clone());
        let updates = {
            let (cfg, memory, io) = (config.updates.clone(), store.updates(), io.clone());
            cx.new(|cx| Updates::new(cfg, &paths, memory, io, cx))
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let bootstrap = cx.new(|cx| {
            let mut q = Query::new(
                (),
                &[Topic::Bootstrap],
                fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                connection.clone(),
                io.clone(),
                cx,
            );
            q.seed(
                BootstrapResult {
                    config: ConfigSummary::Ready {
                        path: "/tmp/config.json".into(),
                        user: "tester".into(),
                        backend_kind: "git".into(),
                        configured: true,
                    },
                    projects: projects_data,
                    binaries: Vec::new(),
                    settings: AppSettings::default(),
                    default_repos_root: "/tmp".into(),
                },
                cx,
            );
            q
        });
        let workstreams = cx.new(|cx| {
            let mut q = Query::new(
                (),
                &[Topic::Workstreams],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                connection.clone(),
                io.clone(),
                cx,
            );
            q.seed(workstreams_data, cx);
            q
        });
        let sessions = cx.new(|cx| {
            let mut q = Query::new(
                (),
                &[Topic::ActiveSessions],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                connection.clone(),
                io.clone(),
                cx,
            );
            q.seed(Vec::<ActiveSession>::new(), cx);
            q
        });
        let ptys = cx.new(|cx| {
            let mut q = Query::new(
                (),
                &[Topic::PtyAgents],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                connection.clone(),
                io.clone(),
                cx,
            );
            q.seed(pty_agents, cx);
            q
        });
        let settings =
            cx.new(|cx| Settings::new(bootstrap.clone(), connection.clone(), io.clone(), cx));
        let services = Services::new(
            connection.clone(),
            io.clone(),
            bootstrap,
            workstreams.clone(),
            sessions.clone(),
            ptys,
            settings,
        );
        cx.set_global(services.clone());
        let nav = cx.new(|cx| {
            Navigation::new(
                services,
                workstreams.clone(),
                sessions.clone(),
                store,
                updates,
                cx,
            )
        });
        let watch = cx.new(|cx| {
            crate::features::session::model::Watch::new(connection.clone(), io.clone(), cx)
        });
        let drafts =
            cx.new(|_| crate::features::session::drafts::Drafts::load(&paths.config, io.clone()));
        let tabs = crate::features::session::tab::SessionTabs::new(
            connection.clone(),
            io.clone(),
            sessions.clone(),
            workstreams.clone(),
            watch,
            drafts,
            nav.downgrade(),
            nav.read(cx).leads.clone(),
        );
        crate::tabs::kinds::register(SESSION, tabs, cx);
        crate::features::session_extras::register(
            connection.clone(),
            io.clone(),
            nav.downgrade(),
            cx,
        );
        crate::features::terminal::register(connection, io, cx);
        let leads = nav.read(cx).leads.clone();
        leads.update(cx, |q, cx| q.seed(leads_data, cx));
        harness_slot = Some(ShellHarness {
            nav: nav.clone(),
            workstreams,
            leads,
        });
        gpui_component::Root::new(nav, window, cx)
    });
    (harness_slot.expect("shell created"), vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|window, cx| {
        Tracker::clear(cx);
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
}

fn click_tracked(vcx: &mut VisualTestContext, id: &str) {
    let bounds = vcx
        .update(|_, cx| Tracker::find(cx, id))
        .unwrap_or_else(|| panic!("expected tracked element {id}"));
    let center = bounds.center();
    vcx.simulate_mouse_move(center, None, Modifiers::default());
    vcx.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn extracted_views_isolate_renders_from_unrelated_shell_updates(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let proj_b = "/tmp/proj-b";
    let (h, vcx) = setup_shell(
        vec![
            sample_project(proj_a, "proj-a"),
            sample_project(proj_b, "proj-b"),
        ],
        vec![
            sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None),
            sample_workstream(
                proj_a,
                "ws-a2",
                "Alpha child",
                Stage::Implement,
                None,
                Some("ws-a1"),
            ),
            sample_workstream(proj_a, "ws-lead", "Lead", Stage::General, None, None),
            sample_workstream(proj_b, "ws-b1", "Beta", Stage::General, None, None),
        ],
        vec![sample_pty("ws-a1", "term-claude", "claude-code")],
        vec![sample_lead(proj_a)],
        cx,
    );

    h.nav.update(vcx, |n, cx| {
        n.tabs("ws-a1").append(TabSpec {
            kind: SESSION.into(),
            title: "Agent".into(),
            ..Default::default()
        });
        n.go(Route::project(proj_a), cx);
    });
    draw(vcx);
    // Second draw ensures cached frames have settled.
    draw(vcx);

    let counts = |vcx: &mut VisualTestContext| {
        h.nav.read_with(vcx, |n, cx| {
            (
                n.sidebar.read(cx).renders(),
                n.board.read(cx).renders(),
                n.lead_dock.read(cx).renders(),
                n.lead_overlay.read(cx).renders(),
                n.session_controls.read(cx).renders(),
            )
        })
    };

    // 1. Sidebar update (e.g. avatar/row update or collapse notification) must NOT re-render BoardView.
    let sidebar = h.nav.read_with(vcx, |n, _| n.sidebar.clone());
    let (s0, b0, _, _, _) = counts(vcx);
    sidebar.update(vcx, |_, cx| cx.notify());
    draw(vcx);
    let (s1, b1, _, _, _) = counts(vcx);
    assert!(s1 > s0, "sidebar should re-render when notified");
    assert_eq!(
        b1, b0,
        "BoardView must not re-render on a Sidebar-only update"
    );
    // Cached BoardView must still replay tracked IDs through Carry.
    assert!(
        vcx.update(|_, cx| Tracker::find(cx, "card:ws-a1").is_some()),
        "cached BoardView must preserve tracked card IDs"
    );

    // 2. BoardView update (toggle card fold) must NOT re-render Sidebar.
    let board = h.nav.read_with(vcx, |n, _| n.board.clone());
    let (s0, b0, _, _, _) = counts(vcx);
    board.update(vcx, |b, cx| b.toggle_fold("ws-a1", cx));
    draw(vcx);
    let (s1, b1, _, _, _) = counts(vcx);
    assert!(
        b1 > b0,
        "BoardView should re-render when toggling a card fold"
    );
    assert_eq!(
        s1, s0,
        "Sidebar must not re-render on a BoardView-only fold toggle"
    );
    assert!(
        vcx.update(|_, cx| Tracker::find(cx, "projects:/tmp/proj-a").is_some()),
        "cached Sidebar must preserve tracked project IDs"
    );

    // 3. LeadDockView 3s HostPoll update must NOT re-render Sidebar or BoardView.
    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| {
            d.lead_go(DockEvent::Expand, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
        });
    });
    draw(vcx);
    let host_query = lead_dock
        .read_with(vcx, |d, _| d.host_poll_query())
        .expect("expanded LeadDockView must start HostPoll");
    let (s0, b0, l0, o0, _) = counts(vcx);
    host_query.update(vcx, |q, cx| {
        q.seed(sample_host_stats(42.0, 4.0 * 1024.0 * 1024.0 * 1024.0), cx);
    });
    draw(vcx);
    let (s1, b1, l1, o1, _) = counts(vcx);
    assert!(
        l1 > l0 || o1 > o0,
        "LeadDockView/LeadDockOverlay should re-render on HostPoll update"
    );
    assert_eq!(
        s1, s0,
        "Sidebar must not re-render on LeadDockView 3s HostPoll tick"
    );
    assert_eq!(
        b1, b0,
        "BoardView must not re-render on LeadDockView 3s HostPoll tick"
    );

    // 4. SessionControls popover navigation must NOT re-render Sidebar.
    h.nav
        .update(vcx, |n, cx| n.go(Route::workstream(proj_a, "ws-a1"), cx));
    draw(vcx);
    draw(vcx);
    let session_controls = h.nav.read_with(vcx, |n, _| n.session_controls.clone());
    session_controls.update(vcx, |c, cx| c.open_menu(Menu::Permission, cx));
    draw(vcx);
    assert_eq!(
        session_controls.read_with(vcx, |c, _| c.open_state()),
        Some(Menu::Permission)
    );
    let (s0, _, _, _, c0) = counts(vcx);
    let moved = vcx
        .update(|window, cx| session_controls.update(cx, |c, cx| c.step_menu("down", window, cx)));
    assert!(moved, "SessionControls menu should move cursor on down");
    draw(vcx);
    let (s1, _, _, _, c1) = counts(vcx);
    assert!(
        c1 > c0,
        "SessionControls should re-render when stepping through its popover menu"
    );
    assert_eq!(
        s1, s0,
        "Sidebar must not re-render when navigating a SessionControls popover"
    );
}

#[gpui::test]
fn follow_project_subscription_count_stays_flat_and_cards_prune_on_switch_and_archive(
    cx: &mut gpui::TestAppContext,
) {
    let proj_a = "/tmp/proj-a";
    let proj_b = "/tmp/proj-b";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "PR Card", Stage::Validate, Some(42), None);
    let ws_a2 = sample_workstream(proj_a, "ws-a2", "Plan Card", Stage::Implement, None, None);
    let ws_b1 = sample_workstream(proj_b, "ws-b1", "Other Card", Stage::General, None, None);
    let (h, vcx) = setup_shell(
        vec![
            sample_project(proj_a, "proj-a"),
            sample_project(proj_b, "proj-b"),
        ],
        vec![ws_a1.clone(), ws_a2.clone(), ws_b1.clone()],
        Vec::new(),
        Vec::new(),
        cx,
    );

    h.nav.update(vcx, |n, cx| {
        n.tabs("ws-a2").append(TabSpec {
            kind: SESSION.into(),
            title: "Agent".into(),
            docs: vec![AttachedDoc {
                path: "thoughts/plan.md".into(),
                role: "plan".into(),
            }],
            ..Default::default()
        });
        n.go(Route::project(proj_a), cx);
    });
    draw(vcx);

    let card_counts = |vcx: &mut VisualTestContext| {
        h.nav
            .read_with(vcx, |n, cx| n.board.read(cx).cards.counts())
    };
    assert_eq!(
        card_counts(vcx),
        (1, 1),
        "board should create 1 PR query and 1 plan query for proj-a"
    );

    let initial_nav_subs = h.nav.read_with(vcx, |n, _| n._subscriptions.len());
    let initial_lead_subs = h
        .nav
        .read_with(vcx, |n, cx| n.lead_dock.read(cx).subscription_count());

    // Repeated project switches must keep subscription counts flat and prune board cards.
    for _ in 0..5 {
        h.nav.update(vcx, |n, cx| n.go(Route::project(proj_b), cx));
        assert_eq!(
            card_counts(vcx),
            (0, 0),
            "switching projects must prune PR and plan queries immediately"
        );
        h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
        h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
        draw(vcx);
        assert_eq!(card_counts(vcx), (1, 1));
    }

    assert_eq!(
        h.nav.read_with(vcx, |n, _| n._subscriptions.len()),
        initial_nav_subs,
        "Navigation._subscriptions must stay flat across repeated follow_project calls"
    );
    assert_eq!(
        h.nav
            .read_with(vcx, |n, cx| n.lead_dock.read(cx).subscription_count()),
        initial_lead_subs,
        "LeadDockView._subscriptions must stay flat across repeated follow_project calls"
    );

    // Archiving (removing) proj-a's workstreams from the live list must prune their card queries.
    h.workstreams.update(vcx, |q, cx| q.seed(vec![ws_b1], cx));
    draw(vcx);
    assert_eq!(
        card_counts(vcx),
        (0, 0),
        "archiving workstreams must prune their PR and plan queries from Cards"
    );
}

#[gpui::test]
fn knowledge_graph_key_interceptor_only_runs_on_home(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![sample_workstream(
            proj_a,
            "ws-a1",
            "Alpha",
            Stage::General,
            None,
            None,
        )],
        Vec::new(),
        Vec::new(),
        cx,
    );
    draw(vcx);
    vcx.update(|window, _| window.activate_window());
    draw(vcx);

    let kg = h
        .nav
        .read_with(vcx, |n, cx| n.dashboard.read(cx).knowledge.clone());
    assert!(
        kg.read_with(vcx, |k, _| k.keys_installed()),
        "KnowledgeGraph keystroke interceptor must be installed on Route::Home"
    );

    let wakes_before = kg.read_with(vcx, |k, _| k.wake_count());
    vcx.simulate_keystrokes("a");
    vcx.run_until_parked();
    let wakes_on_home = kg.read_with(vcx, |k, _| k.wake_count());
    assert!(
        wakes_on_home > wakes_before,
        "keystrokes on Route::Home should wake KnowledgeGraph"
    );

    // Navigate away from Home -> interceptor must uninstall and stop waking on keystrokes.
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);
    assert!(
        !kg.read_with(vcx, |k, _| k.keys_installed()),
        "KnowledgeGraph must drop its keystroke interceptor off Route::Home"
    );
    let wakes_off_before = kg.read_with(vcx, |k, _| k.wake_count());
    vcx.simulate_keystrokes("a b c");
    vcx.run_until_parked();
    assert_eq!(
        kg.read_with(vcx, |k, _| k.wake_count()),
        wakes_off_before,
        "keystrokes off Route::Home must not wake KnowledgeGraph"
    );

    // Returning to Home reinstalls the interceptor cleanly.
    h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
    draw(vcx);
    assert!(
        kg.read_with(vcx, |k, _| k.keys_installed()),
        "KnowledgeGraph must reinstall its keystroke interceptor when returning to Route::Home"
    );
}

#[gpui::test]
fn interacting_with_board_lead_dock_and_session_controls_does_not_reenter_navigation(
    cx: &mut gpui::TestAppContext,
) {
    let proj_a = "/tmp/proj-a";
    let proj_b = "/tmp/proj-b";
    let (h, vcx) = setup_shell(
        vec![
            sample_project(proj_a, "proj-a"),
            sample_project(proj_b, "proj-b"),
        ],
        vec![
            sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None),
            sample_workstream(proj_a, "ws-lead", "Lead", Stage::General, None, None),
            sample_workstream(proj_b, "ws-b1", "Beta", Stage::General, None, None),
        ],
        vec![sample_pty("ws-a1", "term-claude", "claude-code")],
        vec![sample_lead(proj_a)],
        cx,
    );

    h.nav.update(vcx, |n, cx| {
        n.tabs("ws-a1").append(TabSpec {
            kind: SESSION.into(),
            title: "Agent".into(),
            ..Default::default()
        });
        n.go(Route::project(proj_a), cx);
    });
    draw(vcx);

    // BoardView interactions: switch views, open project picker, switch project, click card.
    click_tracked(vcx, "board-view-table");
    draw(vcx);
    click_tracked(vcx, "board-view-triage");
    draw(vcx);
    click_tracked(vcx, "board-view-board");
    draw(vcx);
    click_tracked(vcx, "project-picker");
    draw(vcx);
    click_tracked(vcx, "project-picker:/tmp/proj-b");
    draw(vcx);
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.route.clone()),
        Route::project(proj_b)
    );
    click_tracked(vcx, "card:ws-b1");
    draw(vcx);
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.route.clone()),
        Route::workstream(proj_b, "ws-b1")
    );

    // LeadDockView interactions: expand dock, tick HostPoll, minimize via Navigation::on_dismiss.
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);
    click_tracked(vcx, "lead-dock-expand");
    draw(vcx);
    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| d.lead_go(DockEvent::Settled, window, cx));
    });
    draw(vcx);
    assert_eq!(lead_dock.read_with(vcx, |d, _| d.phase()), DockPhase::Open);
    vcx.update(|window, cx| {
        h.nav
            .update(cx, |n, cx| n.lead_go(DockEvent::Minimize, window, cx));
    });
    vcx.run_until_parked();
    draw(vcx);
    assert_ne!(lead_dock.read_with(vcx, |d, _| d.phase()), DockPhase::Open);

    // SessionControls interactions: open permission popover, arrow + escape, close.
    h.nav
        .update(vcx, |n, cx| n.go(Route::workstream(proj_a, "ws-a1"), cx));
    draw(vcx);
    click_tracked(vcx, "status:permission");
    draw(vcx);
    assert_eq!(
        h.nav
            .read_with(vcx, |n, cx| n.session_controls.read(cx).open_state()),
        Some(Menu::Permission)
    );
    vcx.simulate_keystrokes("down");
    draw(vcx);
    vcx.simulate_keystrokes("escape");
    draw(vcx);

    // Keep leads alive through the test.
    let _ = &h.leads;
}
