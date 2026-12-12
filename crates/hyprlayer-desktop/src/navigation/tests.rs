use std::sync::Arc;

use gpui::{AppContext as _, Entity, Modifiers, MouseButton, VisualTestContext};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary, ProjectView};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::SessionEvent;
use hyprlayer_models::{
    Harness, HostStats, LeadView, PtyAgent, PtyAgentState, Session, SessionState, Stage,
};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_server::streams::SessionFrame;
use hyprlayer_ui::theme;
use hyprlayer_ui::track::Tracker;
use serde_json::json;

use super::{Navigation, Route};
use crate::appearance::{self, ThemeMode};
use crate::config::Config;
use crate::connection::Connection;
use crate::events::Topic;
use crate::features::dashboard::fleet::Activity;
use crate::features::lead::phase::{DockEvent, DockPhase};
use crate::features::session::kept::Kept;
use crate::features::session::live;
use crate::features::session::model::{SessionModel, Watch};
use crate::features::session::store::tests::restored;
use crate::io::Io;
use crate::query::{fetch, Query};
use crate::services::Services;
use crate::settings_store::Settings;
use crate::state::ClientState;
use crate::status_controls::Menu;
use crate::tabs::tree::{AttachedDoc, TabSpec, SESSION};
use crate::update::Updates;

struct ShellHarness {
    _dir: crate::test_support::TempDir,
    nav: Entity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    sessions: Entity<Query<(), Vec<ActiveSession>>>,
    leads: Entity<Query<(), Vec<LeadView>>>,
    watch: Entity<Watch>,
    kept: Entity<Kept>,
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
        last_reply_stale: false,
        spawned_by: None,
        status: Default::default(),
        turn_started_at: None,
        tasks: None,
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
    setup_shell_inner(
        Some(projects_data),
        workstreams_data,
        pty_agents,
        leads_data,
        cx,
    )
}

fn setup_shell_inner(
    projects_data: Option<Vec<ProjectView>>,
    workstreams_data: Vec<WorkstreamView>,
    pty_agents: Vec<PtyAgent>,
    leads_data: Vec<LeadView>,
    cx: &mut gpui::TestAppContext,
) -> (ShellHarness, &mut VisualTestContext) {
    let dir = crate::test_support::TempDir::new("hl-nav-shell-test");
    let paths = dir.app_paths();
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
            if let Some(projects_data) = projects_data {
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
            }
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
        crate::features::review::register_lifecycle(
            services.clone(),
            &paths.config,
            &host_id,
            &io,
            cx,
        );
        let nav = cx.new(|cx| {
            Navigation::new(
                services,
                workstreams.clone(),
                sessions.clone(),
                store,
                updates,
                window,
                cx,
            )
        });
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));
        cx.set_global(live::Restorer {
            connection: connection.clone(),
            io: io.clone(),
            watch: watch.clone(),
            kept: kept.clone(),
        });
        let drafts =
            cx.new(|_| crate::features::session::drafts::Drafts::load(&paths.config, io.clone()));
        let tabs = crate::features::session::tab::SessionTabs::new(
            connection.clone(),
            io.clone(),
            sessions.clone(),
            workstreams.clone(),
            watch.clone(),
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
        crate::features::terminal::register(connection.clone(), io.clone(), cx);
        let leads = nav.read(cx).leads.clone();
        leads.update(cx, |q, cx| q.seed(leads_data, cx));
        harness_slot = Some(ShellHarness {
            _dir: dir,
            nav: nav.clone(),
            connection,
            io,
            workstreams,
            sessions,
            leads,
            watch,
            kept,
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
                n.session_controls.read(cx).renders(),
            )
        })
    };

    let sidebar = h.nav.read_with(vcx, |n, _| n.sidebar.clone());
    let (s0, b0, _) = counts(vcx);
    sidebar.update(vcx, |_, cx| cx.notify());
    draw(vcx);
    let (s1, b1, _) = counts(vcx);
    assert!(s1 > s0, "sidebar should re-render when notified");
    assert_eq!(
        b1, b0,
        "BoardView must not re-render on a Sidebar-only update"
    );
    assert!(
        vcx.update(|_, cx| Tracker::find(cx, "card:ws-a1").is_some()),
        "cached BoardView must preserve tracked card IDs"
    );

    let board = h.nav.read_with(vcx, |n, _| n.board.clone());
    let (s0, b0, _) = counts(vcx);
    board.update(vcx, |b, cx| b.toggle_fold("ws-a1", cx));
    draw(vcx);
    let (s1, b1, _) = counts(vcx);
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
    assert!(
        host_query.read_with(vcx, |q, _| q.last().is_none()),
        "HostPoll starts empty before the first sample arrives"
    );
    let (s0, b0, _) = counts(vcx);
    host_query.update(vcx, |q, cx| {
        q.seed(sample_host_stats(42.0, 4.0 * 1024.0 * 1024.0 * 1024.0), cx);
    });
    draw(vcx);
    let (s1, b1, _) = counts(vcx);
    assert_eq!(
        host_query.read_with(vcx, |q, _| q.last().and_then(|s| s.cpu_percent)),
        Some(42.0),
        "HostPoll sample should land on LeadDockView's query"
    );
    assert_eq!(
        s1, s0,
        "Sidebar must not re-render on LeadDockView 3s HostPoll tick"
    );
    assert_eq!(
        b1, b0,
        "BoardView must not re-render on LeadDockView 3s HostPoll tick"
    );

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
    let cursor_before = h
        .nav
        .read_with(vcx, |n, cx| n.controls_dump(cx)["cursor"].clone());
    let (s0, _, c0) = counts(vcx);
    let moved = vcx
        .update(|window, cx| session_controls.update(cx, |c, cx| c.step_menu("down", window, cx)));
    assert!(moved, "SessionControls menu should move cursor on down");
    draw(vcx);
    let (s1, _, c1) = counts(vcx);
    let cursor_after = h
        .nav
        .read_with(vcx, |n, cx| n.controls_dump(cx)["cursor"].clone());
    assert!(
        c1 > c0,
        "SessionControls should re-render when stepping through its popover menu"
    );
    assert_ne!(
        cursor_after, cursor_before,
        "stepping the SessionControls menu must advance the highlighted row"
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
    let first_queue = h
        .nav
        .read_with(vcx, |n, cx| n.lead_dock.read(cx).lead_queue_entity())
        .expect("proj-a must have an active lead_queue")
        .downgrade();

    // Repeated project switches must drop replaced queue observers and prune board cards.
    for i in 0..5 {
        h.nav.update(vcx, |n, cx| n.go(Route::project(proj_b), cx));
        if i == 0 {
            assert!(
                first_queue.upgrade().is_none(),
                "switching projects must drop the previous lead_queue and its observer"
            );
        }
        assert_eq!(
            h.nav
                .read_with(vcx, |n, cx| n.lead_dock.read(cx).subscription_count()),
            initial_lead_subs,
            "switching projects must replace rather than stack lead_queue observers"
        );
        assert_eq!(
            card_counts(vcx),
            (0, 0),
            "switching projects must prune PR and plan queries immediately"
        );
        h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
        assert_eq!(
            h.nav
                .read_with(vcx, |n, cx| n.lead_dock.read(cx).subscription_count()),
            initial_lead_subs - 1,
            "leaving a project must drop the active lead_queue observer"
        );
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

fn sample_active_session(
    id: &str,
    workstream: &WorkstreamView,
    state: SessionState,
) -> ActiveSession {
    let session: Session = serde_json::from_value(json!({
        "id": id,
        "workstreamId": workstream.item.id,
        "stage": "implement",
        "harness": "claude",
        "claudeSessionId": null,
        "cwd": workstream.item.worktree_path,
        "state": state,
        "model": null,
        "costUsd": null,
        "startedAt": 1_760_000_000_000.0,
        "endedAt": null,
        "exitSummary": null,
        "title": "Agent",
        "working": matches!(state, SessionState::Running),
    }))
    .expect("session json");
    ActiveSession {
        session,
        workstream: workstream.item.clone(),
        background_pending: false,
        glance: None,
    }
}

fn open_working_session_tab(
    h: &ShellHarness,
    vcx: &mut VisualTestContext,
    project: &str,
    workstream: &WorkstreamView,
    session_id: &str,
    registry_state: SessionState,
) -> (Entity<SessionModel>, u32) {
    let ws_id = workstream.item.id.as_str();
    let mut entry = restored(
        vec![SessionEvent::UserMessage {
            text: "work".into(),
            stage: None,
            prompt_name: None,
            client_message_id: None,
            author: None,
        }],
        true,
    );
    entry.id = session_id.into();
    entry.workstream_id = ws_id.into();
    entry.view.state = SessionState::Running;
    entry.view.streaming = true;

    let model = vcx.update(|_, cx| {
        let model = cx.new(|cx| {
            SessionModel::for_test(
                entry,
                h.connection.clone(),
                h.io.clone(),
                h.watch.clone(),
                h.kept.clone(),
                cx,
            )
        });
        live::register(session_id, &model, cx);
        model
    });
    let row = sample_active_session(session_id, workstream, registry_state);
    h.sessions.update(vcx, |q, cx| {
        q.seed(vec![row.clone()], cx);
    });
    let tab_id = h.nav.update(vcx, |n, cx| {
        let id = n.tabs(ws_id).append(TabSpec {
            kind: SESSION.into(),
            key: Some(session_id.into()),
            title: "Agent".into(),
            ..Default::default()
        });
        n.go(Route::workstream(project, ws_id), cx);
        id
    });
    draw(vcx);
    let session_tab = h
        .nav
        .read_with(vcx, |n, _| n.built_view(ws_id, tab_id))
        .and_then(|v| crate::features::session::tab::SessionTab::of(&v))
        .expect("session tab view must be built");
    vcx.update(|window, cx| {
        session_tab.update(cx, |t, cx| t.open_for_test(row, window, cx));
    });
    draw(vcx);
    (model, tab_id)
}

#[gpui::test]
fn board_view_updates_when_open_session_model_changes(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1.clone()],
        Vec::new(),
        Vec::new(),
        cx,
    );

    let (model, _) =
        open_working_session_tab(&h, vcx, proj_a, &ws_a1, "sess-1", SessionState::Running);

    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);
    draw(vcx);

    let board = h.nav.read_with(vcx, |n, _| n.board.clone());
    assert_eq!(
        board.read_with(vcx, |b, _| b.last_rendered_line("ws-a1")),
        Some("thinking…".to_string())
    );

    let renders_before = board.read_with(vcx, |b, _| b.renders());
    model.update(vcx, |m, cx| {
        m.drain_frames_for_test(
            vec![SessionFrame::Bare(SessionEvent::ToolUse {
                id: "tool-1".into(),
                name: "Bash".into(),
                input: json!({ "command": "cargo test" }).to_string(),
                parent_id: None,
            })],
            cx,
        );
    });
    draw(vcx);

    assert!(
        board.read_with(vcx, |b, _| b.renders()) > renders_before,
        "BoardView must re-render when an open SessionModel updates structurally"
    );
    assert_eq!(
        board.read_with(vcx, |b, _| b.last_rendered_line("ws-a1")),
        Some("cargo test".to_string()),
        "BoardView must paint the updated live working line after one draw"
    );

    // Opening assistant text creates a structural row; subsequent PartialText appends do not.
    model.update(vcx, |m, cx| {
        m.drain_frames_for_test(
            vec![SessionFrame::Bare(SessionEvent::PartialText {
                text: "Working".into(),
                parent_id: None,
            })],
            cx,
        );
    });
    draw(vcx);
    let renders_after_open = board.read_with(vcx, |b, _| b.renders());
    model.update(vcx, |m, cx| {
        m.drain_frames_for_test(
            vec![SessionFrame::Bare(SessionEvent::PartialText {
                text: " more".into(),
                parent_id: None,
            })],
            cx,
        );
    });
    draw(vcx);
    assert_eq!(
        board.read_with(vcx, |b, _| b.renders()),
        renders_after_open,
        "PartialText-only tail appends must not re-render cached BoardView"
    );
}

#[gpui::test]
fn closing_working_tab_clears_sidebar_dot(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1.clone()],
        Vec::new(),
        Vec::new(),
        cx,
    );

    // Registry state is Idle so the Working dot comes solely from the open tab's SessionModel.
    let (_model, tab_id) =
        open_working_session_tab(&h, vcx, proj_a, &ws_a1, "sess-1", SessionState::Idle);
    draw(vcx);

    let sidebar = h.nav.read_with(vcx, |n, _| n.sidebar.clone());
    assert_eq!(
        sidebar.read_with(vcx, |s, _| s.last_rendered_activity("ws-a1")),
        Some(Activity::Working),
        "Sidebar must render the Working dot while the working tab is open"
    );

    let renders_before = sidebar.read_with(vcx, |s, _| s.renders());
    h.nav.update(vcx, |n, cx| n.archive_tab(tab_id, cx));
    draw(vcx);

    assert!(
        sidebar.read_with(vcx, |s, _| s.renders()) > renders_before,
        "closing a tab must invalidate cached Sidebar"
    );
    assert_eq!(
        sidebar.read_with(vcx, |s, _| s.last_rendered_activity("ws-a1")),
        None,
        "Sidebar dot must clear once the working tab is closed"
    );
}

#[gpui::test]
fn drop_view_and_tabs_rev_invalidate_sidebar(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1],
        Vec::new(),
        Vec::new(),
        cx,
    );
    draw(vcx);

    let sidebar = h.nav.read_with(vcx, |n, _| n.sidebar.clone());

    // 1. `select_agent_tab` while off the workstream route bumps only `tabs_rev` (neither route
    //    nor `tab_activity_rev` changes), pinning `SidebarProps.tabs_rev` as the cache key.
    let (tabs_before, act_before) = h
        .nav
        .read_with(vcx, |n, _| (n.tabs_rev, n.tab_activity_rev));
    let renders_before = sidebar.read_with(vcx, |s, _| s.renders());
    h.nav.update(vcx, |n, cx| {
        n.select_agent_tab("ws-a1", "sess-other", "Other", cx);
    });
    draw(vcx);
    let (tabs_after_select, act_after_select) = h
        .nav
        .read_with(vcx, |n, _| (n.tabs_rev, n.tab_activity_rev));
    assert_eq!(tabs_after_select, tabs_before + 1);
    assert_eq!(act_after_select, act_before);
    assert!(
        sidebar.read_with(vcx, |s, _| s.renders()) > renders_before,
        "tabs_rev change alone must invalidate cached Sidebar via SidebarProps.tabs_rev"
    );

    // 2. `drop_view` bumps both `tabs_rev` and `tab_activity_rev` directly (not only via
    //    `with_tabs`), and invalidates cached `Sidebar`.
    let spec = TabSpec {
        kind: SESSION.into(),
        key: None,
        title: "New".into(),
        ..Default::default()
    };
    let tab_id = h
        .nav
        .update(vcx, |n, cx| n.open_tab("ws-a1", spec.clone(), cx))
        .expect("opened unstarted session tab");
    draw(vcx);
    let tab = h.nav.read_with(vcx, |n, _| {
        n.state
            .tabs
            .get("ws-a1")
            .and_then(|t| t.tabs.iter().find(|t| t.id == tab_id))
            .cloned()
            .expect("tab present")
    });
    let (tabs_before_drop, act_before_drop) = h
        .nav
        .read_with(vcx, |n, _| (n.tabs_rev, n.tab_activity_rev));
    let renders_before_drop = sidebar.read_with(vcx, |s, _| s.renders());
    let (tabs_after_drop, act_after_drop) = h.nav.update(vcx, |n, cx| {
        n.drop_view("ws-a1", tab, cx);
        let revs = (n.tabs_rev, n.tab_activity_rev);
        cx.notify();
        revs
    });
    assert_eq!(
        tabs_after_drop,
        tabs_before_drop + 1,
        "drop_view must bump tabs_rev outside with_tabs"
    );
    assert_eq!(
        act_after_drop,
        act_before_drop + 1,
        "drop_view must bump tab_activity_rev outside with_tabs"
    );
    draw(vcx);
    assert!(
        sidebar.read_with(vcx, |s, _| s.renders()) > renders_before_drop,
        "drop_view must invalidate cached Sidebar"
    );
}

#[gpui::test]
fn library_page_and_sync_run_on_route_change_not_render(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        cx,
    );

    // Before visiting Library, no LibraryPage exists.
    assert!(h.nav.read_with(vcx, |n, _| n.library.page.is_none()));

    // Navigating to Route::Library builds LibraryPage and syncs status via route observers.
    h.nav.update(vcx, |n, cx| n.go(Route::Library, cx));
    let page = h
        .nav
        .read_with(vcx, |n, _| n.library.page.clone())
        .expect("LibraryPage must be constructed by the route observer before render");
    let builds_before = h.nav.read_with(vcx, |n, _| n.library.page_builds);
    let status_before = h.nav.read_with(vcx, |n, _| n.library.status_sync_updates);
    let web_before = h.nav.read_with(vcx, |n, _| n.library.web_url_watches);
    let page_sync_before = page.read_with(vcx, |p, _| p.sync_updates);
    assert_eq!(builds_before, 1);

    // Repeated renders must not rebuild LibraryPage, re-watch web_url, or re-run sync.follow.
    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.library.page_builds),
        builds_before
    );
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.library.status_sync_updates),
        status_before
    );
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.library.web_url_watches),
        web_before
    );
    assert_eq!(
        page.read_with(vcx, |p, _| p.sync_updates),
        page_sync_before,
        "rendering LibraryPage must not call sync.follow on every frame"
    );
}

#[gpui::test]
fn dashboard_and_knowledge_graph_install_observers_outside_render(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        cx,
    );

    let dashboard = h.nav.read_with(vcx, |n, _| n.dashboard.clone());
    let kg = dashboard.read_with(vcx, |d, _| d.knowledge.clone());

    // Keystroke interceptor is already installed before the first render.
    assert!(kg.read_with(vcx, |k, _| k.keys_installed()));
    assert_eq!(kg.read_with(vcx, |k, _| k.key_install_count()), 1);

    let syncs_before = dashboard.read_with(vcx, |d, _| d.model_sync_count());
    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(
        kg.read_with(vcx, |k, _| k.key_install_count()),
        1,
        "rendering KnowledgeGraph must not reinstall keystroke interceptors"
    );
    assert_eq!(
        dashboard.read_with(vcx, |d, _| d.model_sync_count()),
        syncs_before,
        "rendering Dashboard must not re-sync session model observers"
    );

    // Leaving Home drops the interceptor immediately via Navigation observer, without rendering.
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    assert!(!kg.read_with(vcx, |k, _| k.keys_installed()));

    // Returning to Home reinstalls it once before any render; renders leave counts flat.
    h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
    assert!(kg.read_with(vcx, |k, _| k.keys_installed()));
    assert_eq!(kg.read_with(vcx, |k, _| k.key_install_count()), 2);
    let syncs_after_return = dashboard.read_with(vcx, |d, _| d.model_sync_count());
    assert!(syncs_after_return > syncs_before);

    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(kg.read_with(vcx, |k, _| k.key_install_count()), 2);
    assert_eq!(
        dashboard.read_with(vcx, |d, _| d.model_sync_count()),
        syncs_after_return
    );
}

#[gpui::test]
fn lead_dock_ask_and_host_poll_created_outside_render(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![sample_workstream(
            proj_a,
            "ws-lead",
            "Lead",
            Stage::General,
            None,
            None,
        )],
        Vec::new(),
        vec![sample_lead(proj_a)],
        cx,
    );

    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    assert_eq!(lead_dock.read_with(vcx, |d, _| d.ask_builds), 0);
    assert_eq!(lead_dock.read_with(vcx, |d, _| d.host_poll_starts), 0);

    // Navigating to the project creates LeadAsk via the route/sync observer before any draw().
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    assert_eq!(lead_dock.read_with(vcx, |d, _| d.ask_builds), 1);
    assert!(h.nav.read_with(vcx, |n, cx| n.lead_ask(cx).is_some()));

    let syncs_before = lead_dock.read_with(vcx, |d, _| d.sync_runs);
    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(
        lead_dock.read_with(vcx, |d, _| d.ask_builds),
        1,
        "rendering LeadDockView must not rebuild LeadAsk"
    );
    assert_eq!(
        lead_dock.read_with(vcx, |d, _| d.sync_runs),
        syncs_before,
        "rendering LeadDockView must not trigger sync_lead_state"
    );

    // Expanding and settling starts HostPoll in lead_go(), before draw().
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| {
            d.lead_go(DockEvent::Expand, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
        });
    });
    assert_eq!(lead_dock.read_with(vcx, |d, _| d.host_poll_starts), 1);
    assert!(lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_some()));

    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_starts),
        1,
        "rendering expanded LeadDockView must not restart HostPoll"
    );
}

#[gpui::test]
fn board_card_queries_and_model_observers_run_outside_render(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "PR Card", Stage::Validate, Some(42), None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1],
        Vec::new(),
        Vec::new(),
        cx,
    );

    let board = h.nav.read_with(vcx, |n, _| n.board.clone());
    assert_eq!(board.read_with(vcx, |b, _| b.cards.counts()), (0, 0));

    // Navigating to the board populates card PR queries before draw() via sync observer.
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    assert_eq!(board.read_with(vcx, |b, _| b.cards.counts()), (1, 0));
    let syncs_before = board.read_with(vcx, |b, _| b.sync_runs);
    assert!(syncs_before >= 1);

    for _ in 0..5 {
        draw(vcx);
    }
    assert_eq!(
        board.read_with(vcx, |b, _| b.sync_runs),
        syncs_before,
        "rendering BoardView must not re-run card query / model observer sync"
    );
}

#[gpui::test]
fn library_open_before_bootstrap_does_not_reenter_navigation_and_respects_pause_and_focus(
    cx: &mut gpui::TestAppContext,
) {
    // B2: opening Library while bootstrap has not landed (bootstrap.last() == None) must not
    // double-lease Navigation inside sync_library.
    let (h, vcx) = setup_shell_inner(None, Vec::new(), Vec::new(), Vec::new(), cx);
    h.nav.update(vcx, |n, cx| n.go(Route::Library, cx));
    draw(vcx);
    let page = h
        .nav
        .read_with(vcx, |n, _| n.library.page.clone())
        .expect("LibraryPage must construct cleanly with unseeded bootstrap");
    assert_eq!(
        page.read_with(vcx, |p, cx| p.sync.read(cx).path().map(str::to_string)),
        None
    );

    // M3: leave Library before the list query loads; when rows land later, focus must not jump
    // to the unrendered list_focus.
    let list_query = page
        .read_with(vcx, |p, _| p.list_query())
        .expect("LibraryPage must have a list query");
    let list_focus = page.read_with(vcx, |p, _| p.list_focus_handle());
    h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
    draw(vcx);

    let sample_doc = hyprlayer_core::index::indexer::DocMeta {
        id: "doc-1".into(),
        rel_path: "thoughts/shared/doc-1.md".into(),
        project: Some("proj-a".into()),
        area: hyprlayer_core::index::indexer::Area::Shared,
        scope: "shared".into(),
        profile: None,
        backend: "git".into(),
        fm: hyprlayer_core::docs::frontmatter::Frontmatter {
            title: Some("Doc 1".into()),
            ..Default::default()
        },
        fm_warnings: Vec::new(),
        excerpt: "hello".into(),
        mtime_ms: 1_760_000_000_000.0,
        size_bytes: 128.0,
        unread: false,
        agent: None,
    };
    let result = hyprlayer_core::index::indexer::QueryResult {
        total: 1,
        items: vec![sample_doc],
        projects: 1,
        unread: 0,
    };
    list_query.update(vcx, |q, cx| q.seed(result.clone(), cx));
    vcx.run_until_parked();
    draw(vcx);
    let focused_off_library = vcx.update(|window, _| list_focus.is_focused(window));
    assert!(
        !focused_off_library,
        "M3: list query landing after leaving Library must not steal focus"
    );

    // M1: while off Library, a bootstrap refetch must NOT re-attach LibraryPage.sync.
    let proj_a = "/tmp/proj-a";
    let bootstrap = h.nav.read_with(vcx, |n, _| n.services.bootstrap.clone());
    let syncs_while_away = page.read_with(vcx, |p, _| p.sync_updates);
    bootstrap.update(vcx, |q, cx| {
        q.seed(
            BootstrapResult {
                config: ConfigSummary::Ready {
                    path: "/tmp/config.json".into(),
                    user: "tester".into(),
                    backend_kind: "git".into(),
                    configured: true,
                },
                projects: vec![sample_project(proj_a, "proj-a")],
                binaries: Vec::new(),
                settings: AppSettings::default(),
                default_repos_root: "/tmp".into(),
            },
            cx,
        );
    });
    vcx.run_until_parked();
    assert_eq!(
        page.read_with(vcx, |p, _| p.sync_updates),
        syncs_while_away,
        "M1: bootstrap refetch while off Library must not call sync_thoughts"
    );
    assert_eq!(
        page.read_with(vcx, |p, cx| p.sync.read(cx).path().map(str::to_string)),
        None,
        "M1: LibraryPage.sync must remain paused off Library"
    );

    // M2: returning to Library (with rows already loaded) must focus list_focus and keep focus
    // after Navigation::render runs (shell refocus must not overwrite it).
    h.nav.update(vcx, |n, cx| n.go(Route::Library, cx));
    draw(vcx);
    assert_eq!(
        page.read_with(vcx, |p, cx| p.sync.read(cx).path().map(str::to_string)),
        Some(proj_a.to_string()),
        "returning to Library must resume LibraryPage.sync"
    );
    let focused_on_return = vcx.update(|window, _| list_focus.is_focused(window));
    assert!(
        focused_on_return,
        "M2: returning to Library must focus list_focus after Navigation::render"
    );
}

#[gpui::test]
fn aside_lead_panel_restarts_host_poll_after_segment_switch_and_library_roundtrip(
    cx: &mut gpui::TestAppContext,
) {
    let proj_a = "/tmp/proj-a";
    let ws_lead = sample_workstream(proj_a, "ws-lead", "Lead", Stage::General, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_lead.clone()],
        Vec::new(),
        vec![sample_lead(proj_a)],
        cx,
    );

    // Attach a session tab holding the Lead's session + a written plan so the aside switcher
    // shows both Plan and Lead segments.
    let (model, _tab_id) = open_working_session_tab(
        &h,
        vcx,
        proj_a,
        &ws_lead,
        "sess-lead",
        SessionState::Running,
    );
    model.update(vcx, |m, cx| {
        m.drain_frames_for_test(
            vec![
                SessionFrame::Bare(SessionEvent::ToolUse {
                    id: "tool-plan".into(),
                    name: "Write".into(),
                    input: json!({
                        "file_path": "/tmp/proj-a/thoughts/shared/plans/p1.md",
                        "content": "# Plan\n## Phase 1\n- [ ] step\n",
                    })
                    .to_string(),
                    parent_id: None,
                }),
                SessionFrame::Bare(SessionEvent::ToolResult {
                    tool_use_id: "tool-plan".into(),
                    content: "ok".into(),
                    is_error: false,
                    parent_id: None,
                }),
            ],
            cx,
        );
    });
    h.nav.update(vcx, |n, cx| {
        n.state.changes_hidden = false;
        n.state.aside_view = crate::state::AsideView::Changes;
        cx.notify();
    });
    draw(vcx);

    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_some()),
        "B4: Lead panel in workstream aside must start HostPoll"
    );

    // Real entry point: click Plan segment -> HostPoll stops.
    click_tracked(vcx, "aside-view:plan");
    draw(vcx);
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_none()),
        "switching aside to Plan must stop HostPoll"
    );

    // Real entry point: click Changes (Lead) segment -> HostPoll MUST restart.
    click_tracked(vcx, "aside-view:changes");
    draw(vcx);
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_some()),
        "B4: switching Lead -> Plan -> Lead in aside must restart HostPoll"
    );

    // Real entry point: hide and re-show aside via changes::toggle.
    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            crate::features::changes::toggle(n, window, cx);
        });
    });
    draw(vcx);
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_none()),
        "hiding aside must stop HostPoll"
    );
    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            crate::features::changes::toggle(n, window, cx);
        });
    });
    draw(vcx);
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_some()),
        "B4: showing aside again must restart HostPoll"
    );

    // Route to Library and back to ws-lead -> HostPoll stops on Library and restarts on return.
    h.nav.update(vcx, |n, cx| n.go(Route::Library, cx));
    draw(vcx);
    assert!(lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_none()));

    h.nav
        .update(vcx, |n, cx| n.go(Route::workstream(proj_a, "ws-lead"), cx));
    draw(vcx);
    assert!(
        lead_dock.read_with(vcx, |d, _| d.host_poll_query().is_some()),
        "B4: workstream -> Library -> workstream roundtrip must restart aside HostPoll"
    );
}

#[gpui::test]
fn sessions_button_follows_expanded_lead_workstream_on_board(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_lead = sample_workstream(proj_a, "ws-lead", "Lead", Stage::General, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_lead],
        Vec::new(),
        vec![sample_lead(proj_a)],
        cx,
    );

    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);
    assert_eq!(
        vcx.update(
            |_, cx| crate::features::session_extras::sessions::dump(cx)["workstream"].clone()
        ),
        serde_json::Value::Null,
        "collapsed Lead on board should leave AgentSessions following None"
    );

    // Real entry point: expand the Lead on the project board.
    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| {
            d.lead_go(DockEvent::Expand, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
        });
    });
    vcx.run_until_parked();
    draw(vcx);
    assert_eq!(
        vcx.update(
            |_, cx| crate::features::session_extras::sessions::dump(cx)["workstream"].clone()
        ),
        json!("ws-lead"),
        "B5: expanding Lead on a project board must make AgentSessions follow the Lead workstream"
    );

    // Collapsing the Lead clears AgentSessions.workstream back to None.
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| {
            d.lead_go(DockEvent::Minimize, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
        });
    });
    vcx.run_until_parked();
    draw(vcx);
    assert_eq!(
        vcx.update(
            |_, cx| crate::features::session_extras::sessions::dump(cx)["workstream"].clone()
        ),
        serde_json::Value::Null,
        "B5: collapsing Lead on a project board must stop AgentSessions from following ws-lead"
    );
}

#[gpui::test]
fn navigation_toggle_scripts_dock_opens_and_closes_without_double_lease(
    cx: &mut gpui::TestAppContext,
) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "Alpha", Stage::Implement, None, None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1],
        Vec::new(),
        Vec::new(),
        cx,
    );

    h.nav
        .update(vcx, |n, cx| n.go(Route::workstream(proj_a, "ws-a1"), cx));
    draw(vcx);

    // Real entry point: Navigation::on_terminal_open -> toggle_scripts_dock -> Scripts::toggle.
    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            n.on_terminal_open(&crate::keymap::TerminalOpen, window, cx);
        });
    });
    draw(vcx);
    assert!(
        h.nav
            .read_with(vcx, |n, cx| n.scripts.read(cx).dock.ws("ws-a1").open()),
        "B1: on_terminal_open must open scripts dock without panicking"
    );

    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            n.on_terminal_open(&crate::keymap::TerminalOpen, window, cx);
        });
    });
    draw(vcx);
    assert!(
        !h.nav
            .read_with(vcx, |n, cx| n.scripts.read(cx).dock.ws("ws-a1").open()),
        "B1: second on_terminal_open must close scripts dock cleanly"
    );
}

#[gpui::test]
fn board_preserves_caches_and_folds_within_project_and_resyncs_cards_on_model_change(
    cx: &mut gpui::TestAppContext,
) {
    let proj_a = "/tmp/proj-a";
    let ws_a1 = sample_workstream(proj_a, "ws-a1", "PR Card", Stage::Validate, Some(42), None);
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_a1.clone()],
        Vec::new(),
        Vec::new(),
        cx,
    );

    let (model, _) =
        open_working_session_tab(&h, vcx, proj_a, &ws_a1, "sess-1", SessionState::Running);
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);

    let board = h.nav.read_with(vcx, |n, _| n.board.clone());
    assert_eq!(board.read_with(vcx, |b, _| b.cards.counts()), (1, 0));
    board.update(vcx, |b, cx| b.toggle_fold("ws-a1", cx));
    assert!(board.read_with(vcx, |b, _| b.cards.is_fold_open("ws-a1")));

    // M4: navigating from board -> workstream in the SAME project -> back to board must keep
    // PR card caches and open folds intact.
    h.nav
        .update(vcx, |n, cx| n.go(Route::workstream(proj_a, "ws-a1"), cx));
    draw(vcx);
    assert_eq!(
        board.read_with(vcx, |b, _| b.cards.counts()),
        (1, 0),
        "M4: leaving board for a workstream in the same project must keep card caches"
    );
    assert!(
        board.read_with(vcx, |b, _| b.cards.is_fold_open("ws-a1")),
        "M4: leaving board for a workstream in the same project must keep open folds"
    );
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj_a), cx));
    draw(vcx);
    assert_eq!(board.read_with(vcx, |b, _| b.cards.counts()), (1, 0));
    assert!(board.read_with(vcx, |b, _| b.cards.is_fold_open("ws-a1")));

    // M5: structural model updates (e.g. a session entering a pending question / needs_you)
    // must re-run sync_subscriptions outside render so column-dependent card reads update.
    let syncs_before = board.read_with(vcx, |b, _| b.sync_runs);
    model.update(vcx, |m, cx| {
        m.drain_frames_for_test(
            vec![SessionFrame::Bare(SessionEvent::ToolUse {
                id: "tool-1".into(),
                name: "Bash".into(),
                input: json!({ "command": "cargo test" }).to_string(),
                parent_id: None,
            })],
            cx,
        );
    });
    assert!(
        board.read_with(vcx, |b, _| b.sync_runs) > syncs_before,
        "M5: structural session model change must re-run BoardView::sync_subscriptions outside render"
    );
}

#[gpui::test]
fn workshop_renders_prompts_skills_and_agents_without_panicking(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        cx,
    );
    let settings = h.nav.read_with(vcx, |n, _| n.services.settings.clone());
    settings.update(vcx, |s, cx| s.seed(AppSettings::default(), cx));

    for section in [
        crate::features::workshop::Section::Prompts,
        crate::features::workshop::Section::Skills,
        crate::features::workshop::Section::Agents,
        crate::features::workshop::Section::System,
    ] {
        h.nav
            .update(vcx, |n, cx| n.open_workshop(section, None, cx));
        draw(vcx);
    }
}

#[gpui::test]
fn archiving_workstream_drops_its_views_and_live_session_model(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let ws_keep = sample_workstream(proj_a, "ws-keep", "Keep", Stage::Implement, None, None);
    let ws_archive = sample_workstream(
        proj_a,
        "ws-archive",
        "Archiveme",
        Stage::Implement,
        None,
        None,
    );
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        vec![ws_keep.clone(), ws_archive.clone()],
        Vec::new(),
        Vec::new(),
        cx,
    );

    let (keep_model, keep_tab) = open_working_session_tab(
        &h,
        vcx,
        proj_a,
        &ws_keep,
        "sess-keep",
        SessionState::Running,
    );
    let (archive_model, archive_tab) = open_working_session_tab(
        &h,
        vcx,
        proj_a,
        &ws_archive,
        "sess-archive",
        SessionState::Running,
    );
    // Drop our local strong handles so only the mounted SessionTab views hold the models.
    drop(keep_model);
    drop(archive_model);

    vcx.update(|_, cx| {
        assert_eq!(
            live::ids(cx),
            vec!["sess-archive".to_string(), "sess-keep".to_string()]
        );
    });
    assert!(h.nav.read_with(vcx, |n, _| n
        .built_view("ws-archive", archive_tab)
        .is_some()));

    // Archiving `ws-archive` leaves only `ws-keep` in the settled active workstreams list.
    let live_ws: std::collections::HashSet<String> = ["ws-keep".to_string()].into_iter().collect();
    h.nav.update(vcx, |n, cx| {
        n.retain_live_workstreams(&live_ws, true, cx);
    });
    vcx.run_until_parked();

    assert!(
        h.nav.read_with(vcx, |n, _| n
            .built_view("ws-archive", archive_tab)
            .is_none()),
        "archived workstream's mounted tab view must be dropped"
    );
    assert!(
        h.nav
            .read_with(vcx, |n, _| n.built_view("ws-keep", keep_tab).is_some()),
        "active workstream's mounted tab view must stay alive"
    );
    assert_eq!(
        h.nav.read_with(vcx, |n, _| n.route.clone()),
        Route::project(proj_a),
        "route must leave the archived workstream for its project board"
    );
    vcx.update(|_, cx| {
        assert_eq!(
            live::ids(cx),
            vec!["sess-keep".to_string()],
            "archived workstream's session model must leave live::ids"
        );
    });
}

/// The panel hugs its rows and ends at its footer: the list stops at 420px, or sooner on a short
/// window, where it leaves the footer above the status bar (`CHROME_PX + STATUS_BAR_HEIGHT`).
#[gpui::test]
fn archive_panel_is_header_capped_list_and_footer(cx: &mut gpui::TestAppContext) {
    use gpui::{px, size, Bounds, Pixels};
    use hyprlayer_core::runtime::workstreams::ArchivedPr;
    let (h, vcx) = setup_shell(vec![], vec![], vec![], vec![], cx);
    let seed = |vcx: &mut VisualTestContext, n: usize| {
        let list: Vec<_> = (0..n)
            .map(|i| {
                crate::features::archive::tests::archived(
                    i,
                    &format!("feature/branch-{i:03}"),
                    ArchivedPr::Merged { number: i as u32 },
                    56e6,
                )
            })
            .collect();
        vcx.update(|_, cx| {
            h.nav
                .update(cx, |n, cx| n.archived.update(cx, |q, cx| q.seed(list, cx)))
        });
        draw(vcx);
    };
    let find = |vcx: &mut VisualTestContext, id: &str| -> Bounds<Pixels> {
        vcx.update(|_, cx| Tracker::find(cx, id))
            .unwrap_or_else(|| panic!("{id} is painted"))
    };
    // Bounds snap to whole pixels, so neighbours may differ by one.
    let near = |a: Pixels, b: Pixels| (a - b).abs() <= px(1.);
    let ends_at_footer = |vcx: &mut VisualTestContext| {
        let (panel, list, footer) = (
            find(vcx, "archive"),
            find(vcx, "archive-list"),
            find(vcx, "archive-footer"),
        );
        assert!(
            near(panel.bottom(), footer.bottom() + px(1.)),
            "the panel ends at its footer: {panel:?} {footer:?}"
        );
        assert!(
            near(footer.origin.y, list.bottom()),
            "the footer sits right under the list: {footer:?} {list:?}"
        );
        (panel, list)
    };
    vcx.simulate_resize(size(px(1200.), px(1400.)));
    vcx.update(|window, cx| h.nav.update(cx, |n, cx| n.open_archive(window, cx)));
    seed(vcx, 3);
    let (_, three) = ends_at_footer(vcx);
    assert!(
        three.size.height > px(0.) && three.size.height < px(420.),
        "3 rows take their own height: {three:?}"
    );

    seed(vcx, 40);
    let (_, list) = ends_at_footer(vcx);
    assert_eq!(list.size.height, px(420.), "40 rows stop at 420px");

    vcx.simulate_resize(size(px(1200.), px(500.)));
    draw(vcx);
    let (panel, list) = ends_at_footer(vcx);
    assert!(
        near(list.size.height, px(500. - 211.)),
        "a short window shrinks the list: {list:?}"
    );
    assert!(
        panel.bottom() <= px(500. - 34.),
        "the footer stays above the status bar: {panel:?}"
    );

    vcx.update(|_, cx| {
        h.nav.update(cx, |n, cx| {
            n.archive_error("Permission denied (os error 13)", cx)
        })
    });
    draw(vcx);
    let (panel, with_error) = ends_at_footer(vcx);
    find(vcx, "archive-error");
    assert!(
        with_error.size.height < list.size.height,
        "the error note takes its room from the list: {with_error:?}"
    );
    assert!(
        panel.bottom() <= px(500. - 34.),
        "an error note keeps the footer above the status bar: {panel:?}"
    );
}

#[gpui::test]
fn a_purge_that_empties_the_list_keeps_its_result(cx: &mut gpui::TestAppContext) {
    use hyprlayer_core::runtime::workstreams::ArchivedPr;
    let (h, vcx) = setup_shell(vec![], vec![], vec![], vec![], cx);
    let rows: Vec<_> = (0..5)
        .map(|i| {
            crate::features::archive::tests::archived(
                i,
                &format!("feature/branch-{i:03}"),
                ArchivedPr::Merged { number: i as u32 },
                56e6,
            )
        })
        .collect();
    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            n.archived.update(cx, |q, cx| q.seed(rows.clone(), cx));
            n.open_archive(window, cx);
        })
    });
    draw(vcx);
    vcx.update(|_, cx| h.nav.update(cx, |n, cx| n.purged_all(&rows, cx)));
    draw(vcx);
    let painted =
        |vcx: &mut VisualTestContext, id: &str| vcx.update(|_, cx| Tracker::find(cx, id)).is_some();
    assert!(painted(vcx, "archive-empty"), "every archive went");
    assert!(
        painted(vcx, "archive-purge-result"),
        "the result line outlives the list"
    );
    let dump = vcx.update(|_, cx| {
        let n = h.nav.read(cx);
        match &n.overlay {
            Some(super::Overlay::Archive(p)) => p.read(cx).dump(n, cx),
            _ => panic!("the archive is open"),
        }
    });
    assert_eq!(dump["purged"], "Deleted 5 · 280 MB freed");
}

#[gpui::test]
fn search_palette_hugs_its_results(cx: &mut gpui::TestAppContext) {
    use gpui::px;
    let (h, vcx) = setup_shell(vec![], vec![], vec![], vec![], cx);
    vcx.update(|window, cx| {
        h.nav.update(cx, |n, cx| {
            n.on_search(&crate::keymap::SearchOpen, window, cx)
        })
    });
    draw(vcx);
    let panel = vcx
        .update(|_, cx| Tracker::find(cx, "search"))
        .expect("search is painted");
    assert!(
        panel.size.height < px(200.),
        "one hint line, not the 420px cap: {panel:?}"
    );
}

/// Home counts every project's thoughts; its way into the Library shows that same set, whichever
/// project the Library was last scoped to.
#[gpui::test]
fn home_opens_the_library_unscoped(cx: &mut gpui::TestAppContext) {
    let proj_a = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        cx,
    );
    let scope = |vcx: &mut gpui::VisualTestContext| {
        vcx.run_until_parked();
        let page = h
            .nav
            .read_with(vcx, |n, _| n.library.page.clone())
            .expect("the Library page");
        page.read_with(vcx, |p, _| p.search.project.clone())
    };
    h.nav.update(vcx, |n, cx| {
        n.state.library.last_project = Some("proj-a".into());
        n.go(Route::Library, cx);
    });
    assert_eq!(
        scope(vcx),
        Some("proj-a".into()),
        "the rail's way in keeps the scope"
    );
    h.nav.update(vcx, |n, cx| n.go(Route::Home, cx));
    h.nav.update(vcx, |n, cx| n.open_library_unscoped(cx));
    assert_eq!(scope(vcx), None);
}

/// A folder project holds no thoughts, so visiting one leaves the Library's scope where it was:
/// scoping to its `""` would hide every thought Home counts, and alias every other folder project.
#[gpui::test]
fn a_folder_project_visit_keeps_the_library_scope(cx: &mut gpui::TestAppContext) {
    let (proj_a, folder) = ("/tmp/proj-a", "/tmp/notes");
    let folder_view: ProjectView = serde_json::from_value(json!({
        "path": folder,
        "mapped_name": "notes",
        "thoughts_project": "",
        "profile": null,
        "backend_kind": "git",
        "exists_on_disk": true,
        "origin_url": null,
        "source": "folder",
    }))
    .expect("project view json");
    let (h, vcx) = setup_shell(
        vec![sample_project(proj_a, "proj-a"), folder_view],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        cx,
    );
    h.nav.update(vcx, |n, cx| {
        n.state.library.last_project = Some("proj-a".into());
        n.go(
            Route::Project {
                path: folder.into(),
                item: None,
            },
            cx,
        );
    });
    vcx.run_until_parked();
    h.nav.update(vcx, |n, cx| n.go(Route::Library, cx));
    vcx.run_until_parked();
    let page = h
        .nav
        .read_with(vcx, |n, _| n.library.page.clone())
        .expect("the Library page");
    assert_eq!(
        page.read_with(vcx, |p, _| p.search.project.clone()),
        Some("proj-a".into())
    );
}

/// A peer announcing `features` that answers `restart_lead` with `now` and notes the project,
/// lists `leads`, and refuses anything else.
fn lead_restart_server(
    io: &Io,
    features: Vec<String>,
    leads: Vec<LeadView>,
    now: bool,
) -> (Arc<RpcClient>, Arc<std::sync::Mutex<Vec<String>>>) {
    use hyprlayer_proto::{Outcome, WireError, PROTOCOL_VERSION};
    use hyprlayer_server::rpc::{Request, Response};
    use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
    let restarted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let noted = restarted.clone();
    let client = io.handle().block_on(async move {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let (rd, wr) = tokio::io::split(theirs);
            let (mut reader, mut writer) = (FrameReader::new(rd), FrameWriter::new(wr));
            let _ = reader.next_control().await;
            let hello = Control::Hello {
                protocol_version: PROTOCOL_VERSION,
                build: None,
                version: None,
                features,
                stream_window: None,
            };
            let _ = writer.write_control(&hello).await;
            while let Ok(Some(control)) = reader.next_control().await {
                let Control::Request { id, body } = control else {
                    continue;
                };
                let outcome = match body {
                    // server-compat: gated on lead_restart
                    Request::RestartLead { project_path } => {
                        noted.lock().unwrap().push(project_path);
                        Outcome::Ok(Response::RestartLead(now))
                    }
                    Request::ListLeads {} => Outcome::Ok(Response::ListLeads(leads.clone())),
                    _ => Outcome::Err(WireError::internal("not scripted")),
                };
                let _ = writer
                    .write_control(&Control::Response { id, outcome })
                    .await;
            }
        });
        RpcClient::connect(ours).await.expect("the peer says hello")
    });
    (client, restarted)
}

fn open_lead_panel(
    features: Vec<String>,
    now: bool,
    cx: &mut gpui::TestAppContext,
) -> (
    ShellHarness,
    &mut VisualTestContext,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let proj = "/tmp/proj-a";
    let (h, vcx) = setup_shell(
        vec![sample_project(proj, "Alpha")],
        vec![sample_workstream(
            proj,
            "ws-lead",
            "Lead",
            Stage::General,
            None,
            None,
        )],
        Vec::new(),
        vec![sample_lead(proj)],
        cx,
    );
    let (client, restarted) = lead_restart_server(&h.io, features, vec![sample_lead(proj)], now);
    h.connection
        .update(vcx, |c, cx| c.attach_for_test(client, cx));
    h.nav.update(vcx, |n, cx| n.go(Route::project(proj), cx));
    draw(vcx);
    let lead_dock = h.nav.read_with(vcx, |n, _| n.lead_dock.clone());
    vcx.update(|window, cx| {
        lead_dock.update(cx, |d, cx| {
            d.lead_go(DockEvent::Expand, window, cx);
            d.lead_go(DockEvent::Settled, window, cx);
        });
    });
    draw(vcx);
    (h, vcx, restarted)
}

fn toast_after(h: &ShellHarness, vcx: &mut VisualTestContext) -> Option<String> {
    for _ in 0..50 {
        draw(vcx);
        let shown = h.nav.read_with(vcx, |n, _| {
            n.toast.as_ref().map(|t| t.dump()["message"].to_string())
        });
        if shown.is_some() {
            return shown;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    None
}

#[gpui::test]
fn the_lead_panels_restart_restarts_the_projects_lead(cx: &mut gpui::TestAppContext) {
    let features = vec![hyprlayer_proto::LEAD_RESTART.to_string()];
    let (h, vcx, restarted) = open_lead_panel(features, true, cx);

    click_tracked(vcx, "lead-dock-panel-restart");

    assert_eq!(toast_after(&h, vcx).as_deref(), Some("\"Lead restarted\""));
    assert_eq!(*restarted.lock().unwrap(), ["/tmp/proj-a"]);
}

#[gpui::test]
fn a_restart_mid_turn_says_it_waits_for_the_turn(cx: &mut gpui::TestAppContext) {
    let features = vec![hyprlayer_proto::LEAD_RESTART.to_string()];
    let (h, vcx, _) = open_lead_panel(features, false, cx);

    click_tracked(vcx, "lead-dock-panel-restart");

    assert_eq!(
        toast_after(&h, vcx).as_deref(),
        Some("\"The Lead restarts once its turn ends\"")
    );
}

#[gpui::test]
fn an_older_server_is_never_asked_to_restart_the_lead(cx: &mut gpui::TestAppContext) {
    let (h, vcx, restarted) = open_lead_panel(Vec::new(), true, cx);

    click_tracked(vcx, "lead-dock-panel-restart");

    let shown = toast_after(&h, vcx).unwrap_or_default();
    assert!(shown.contains("can't restart the Lead"), "{shown}");
    assert!(restarted.lock().unwrap().is_empty());
}
