use super::*;
use gpui::{point, px, size, TestAppContext, WeakEntity};
use hyprlayer_client::paths::AppPaths;
use hyprlayer_ui::theme;
use hyprlayer_ui::track::Tracker;

use crate::connection::Connection;
use crate::io::Io;

struct EmptyRoot;
impl Render for EmptyRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn setup_panel(cx: &mut TestAppContext) -> (Entity<ChangesPanel>, &mut gpui::VisualTestContext) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hl-changes-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let paths = AppPaths {
        config: dir.join("config"),
        data: dir.join("data"),
        log: dir.join("logs"),
    };
    let config = crate::config::Config::new("test".into(), paths, None).expect("config");
    let io = Io::start();
    let look = crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(look.mode, look.tokens, cx);
    });
    let (_, vcx) = cx.add_window_view(|_, _| EmptyRoot);
    let panel = vcx.update(|_, cx| {
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let services = ShellServices {
            nav: WeakEntity::new_invalid(),
            connection: connection.clone(),
            io: io.clone(),
        };
        let workstreams = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let sessions = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let bootstrap = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let settings = cx.new(|cx| Settings::new(bootstrap, connection, io, cx));
        cx.new(|cx| {
            ChangesPanel::new(
                services,
                "ws-test".into(),
                false,
                workstreams,
                sessions,
                settings,
                cx,
            )
        })
    });
    (panel, vcx)
}

fn sample_status(n: usize) -> WorktreeGitStatus {
    let unstaged = (0..n)
        .map(|i| GitFileEntry {
            path: format!("src/dir-{}/file-{i:03}.rs", i % 10),
            old_path: None,
            change: "modified".into(),
        })
        .collect();
    WorktreeGitStatus {
        staged: Vec::new(),
        unstaged,
    }
}

fn sample_commits(n: usize) -> Vec<CommitEntry> {
    (0..n)
        .map(|i| CommitEntry {
            sha: format!("sha-{i:04}abcdef"),
            subject: format!("Commit number {i}"),
            author: "alice".into(),
            time_ms: 1_760_000_000_000.0 - (i as f64) * 60_000.0,
        })
        .collect()
}

#[gpui::test]
fn changes_and_commits_virtualize_500_rows(cx: &mut TestAppContext) {
    let (panel, cx) = setup_panel(cx);
    panel.update(cx, |p, _| {
        p.test_status = Some(sample_status(500));
        p.test_commits = Some(sample_commits(500));
        p.built_change_rows.set(0);
    });
    cx.update(|_, cx| Tracker::clear(cx));
    cx.draw(point(px(0.), px(0.)), size(px(320.), px(600.)), |_, _| {
        div().size_full().flex().child(panel.clone())
    });

    let built_changes = panel.read_with(cx, |p, _| p.built_change_rows.get());
    assert!(
        built_changes > 0 && built_changes < 50,
        "expected only visible + overdraw rows for 500 changes, got {built_changes}"
    );
    let dumped = panel.read_with(cx, |p, cx| {
        p.dump(cx)["unstaged"].as_array().map(Vec::len).unwrap_or(0)
    });
    assert_eq!(
        dumped, 500,
        "dump() must enumerate all 500 unstaged changes"
    );
    cx.update(|_, cx| {
        assert!(Tracker::find(cx, "change:u:src/dir-0/file-000.rs").is_some());
        assert!(Tracker::find(cx, "change:u:src/dir-9/file-499.rs").is_none());
    });

    // Switch to Commits pane and verify 500 commits are also virtualized.
    panel.update(cx, |p, _| {
        p.pane = Pane::Commits;
        p.built_commit_rows.set(0);
    });
    cx.update(|_, cx| Tracker::clear(cx));
    cx.draw(point(px(0.), px(0.)), size(px(320.), px(600.)), |_, _| {
        div().size_full().flex().child(panel.clone())
    });

    let built_commits = panel.read_with(cx, |p, _| p.built_commit_rows.get());
    assert!(
        built_commits > 0 && built_commits < 50,
        "expected only visible + overdraw rows for 500 commits, got {built_commits}"
    );
    cx.update(|_, cx| {
        assert!(Tracker::find(cx, "commit:sha-0000abcdef").is_some());
        assert!(Tracker::find(cx, "commit:sha-0499abcdef").is_none());
    });
}

#[gpui::test]
fn tree_is_memoized_across_folder_toggles_and_renders(cx: &mut TestAppContext) {
    let (panel, cx) = setup_panel(cx);
    panel.update(cx, |p, _| {
        p.test_status = Some(sample_status(200));
        p.layout = Layout::Tree;
    });
    let draw = |cx: &mut gpui::VisualTestContext, panel: &Entity<ChangesPanel>| {
        cx.draw(point(px(0.), px(0.)), size(px(320.), px(600.)), |_, _| {
            div().size_full().flex().child(panel.clone())
        });
    };

    draw(cx, &panel);
    assert_eq!(panel.read_with(cx, |p, _| p.tree_builds.get()), 1);

    // Collapsing a folder and redrawing must reuse the cached BTreeMap.
    panel.update(cx, |p, cx| {
        p.collapsed.insert((false, "src/dir-0".into()));
        cx.notify();
    });
    draw(cx, &panel);
    assert_eq!(panel.read_with(cx, |p, _| p.tree_builds.get()), 1);

    // Advancing status_rev invalidates and rebuilds once.
    panel.update(cx, |p, cx| {
        p.status_rev += 1;
        cx.notify();
    });
    draw(cx, &panel);
    assert_eq!(panel.read_with(cx, |p, _| p.tree_builds.get()), 2);
}

#[gpui::test]
fn gate_moved_fires_only_on_real_gate_change(cx: &mut TestAppContext) {
    struct Watcher;
    impl Render for Watcher {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    let (panel, cx) = setup_panel(cx);
    let fires = Rc::new(Cell::new(0usize));
    let initial = ship::Gate {
        live_pr: false,
        blocked: Some("Checking".into()),
        ready: false,
        shipping: false,
    };
    panel.update(cx, |p, _| {
        p.test_gate = Some(Some(initial.clone()));
        p.last_gate = Some(initial.clone());
    });
    let _watcher = cx.update(|_, cx| {
        let f = fires.clone();
        cx.new(|cx| {
            cx.observe_global::<GateMoved>(move |_, _| f.set(f.get() + 1))
                .detach();
            Watcher
        })
    });
    cx.run_until_parked();
    fires.set(0);

    // Tab switches, layout toggles, and folder toggles must not emit GateMoved.
    panel.update(cx, |p, cx| {
        p.pane = Pane::Commits;
        cx.notify();
    });
    cx.run_until_parked();
    panel.update(cx, |p, cx| {
        p.pane = Pane::Changes;
        p.layout = Layout::Tree;
        p.collapsed.insert((false, "src".into()));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        fires.get(),
        0,
        "tab and folder toggles must not emit GateMoved"
    );

    // A real gate transition emits GateMoved exactly once.
    let ready = ship::Gate {
        live_pr: false,
        blocked: None,
        ready: true,
        shipping: false,
    };
    panel.update(cx, |p, cx| {
        p.test_gate = Some(Some(ready));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(fires.get(), 1, "a real gate change must emit GateMoved");

    // Another notify with the same gate emits nothing.
    panel.update(cx, |p, cx| {
        p.base_menu = !p.base_menu;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(fires.get(), 1);
}

#[gpui::test]
fn worktree_changed_refetches_only_currently_open_dirs(cx: &mut TestAppContext) {
    let (panel, cx) = setup_panel(cx);
    panel.update(cx, |p, cx| {
        p.open_dir("src".into(), cx);
        p.open_dir("tests".into(), cx);
        // Close "tests", leaving only "src" open.
        p.open_dir("tests".into(), cx);
        assert!(p.open_dirs.contains("src"));
        assert!(!p.open_dirs.contains("tests"));
        assert!(p.dirs.contains_key("tests"));
        p.refresh(cx);
    });
    panel.read_with(cx, |p, _| {
        assert_eq!(p.dir_seen_gen.get("src"), Some(&p.dir_gen));
        assert!(
            p.dir_seen_gen.get("tests").copied().unwrap_or(0) < p.dir_gen,
            "closed dir must not be refreshed on WorktreeChanged"
        );
    });

    // Reopening "tests" refreshes it on demand.
    panel.update(cx, |p, cx| p.open_dir("tests".into(), cx));
    panel.read_with(cx, |p, _| {
        assert_eq!(p.dir_seen_gen.get("tests"), Some(&p.dir_gen));
    });
}

#[gpui::test]
fn workstreams_update_notifies_changes_panel_and_emits_gate_moved(cx: &mut TestAppContext) {
    let (panel, cx) = setup_panel(cx);
    let fires = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let fires_obs = fires.clone();
    let _sub = cx.update(|_, cx| {
        cx.observe_global::<GateMoved>(move |_| {
            fires_obs.set(fires_obs.get() + 1);
        })
    });
    cx.run_until_parked();
    fires.set(0);

    let ready = ship::Gate {
        live_pr: false,
        blocked: None,
        ready: true,
        shipping: false,
    };
    let workstreams = panel.update(cx, |p, _| {
        p.test_gate = Some(Some(ready));
        p.workstreams.clone()
    });
    // Notify only `workstreams` (not `panel`); observing `workstreams` must wake `ChangesPanel`.
    workstreams.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(
        fires.get(),
        1,
        "ChangesPanel must observe workstreams so GateMoved fires when workstream metadata changes"
    );
}
