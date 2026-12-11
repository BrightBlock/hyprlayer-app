use super::*;
use gpui::{point, px, size, TestAppContext, WeakEntity};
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

fn setup_panel(
    cx: &mut TestAppContext,
) -> (
    crate::test_support::TempDir,
    Entity<ChangesPanel>,
    &mut gpui::VisualTestContext,
) {
    let dir = crate::test_support::TempDir::new("hl-changes-test");
    let paths = dir.app_paths();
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
    (dir, panel, vcx)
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
    let (_dir, panel, cx) = setup_panel(cx);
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
    let (_dir, panel, cx) = setup_panel(cx);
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

    let (_dir, panel, cx) = setup_panel(cx);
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
    let (_dir, panel, cx) = setup_panel(cx);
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
    let (_dir, panel, cx) = setup_panel(cx);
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

#[gpui::test]
fn changes_list_rows_do_not_overlap_and_span_panel_width(cx: &mut TestAppContext) {
    let (_dir, panel, cx) = setup_panel(cx);
    let status = WorktreeGitStatus {
        staged: Vec::new(),
        unstaged: vec![
            GitFileEntry {
                path: "counter.txt".into(),
                old_path: None,
                change: "untracked".into(),
            },
            GitFileEntry {
                path: "src/file01.rs".into(),
                old_path: None,
                change: "modified".into(),
            },
        ],
    };
    panel.update(cx, |p, _| {
        p.test_status = Some(status);
        p.layout = Layout::List;
    });
    cx.update(|_, cx| Tracker::clear(cx));
    cx.draw(point(px(0.), px(0.)), size(px(390.), px(600.)), |_, _| {
        div().size_full().flex().child(panel.clone())
    });

    cx.update(|_, cx| {
        let toggle_list = Tracker::find(cx, "changes-view:list").expect("list toggle");
        let toggle_tree = Tracker::find(cx, "changes-view:tree").expect("tree toggle");
        let unstaged = Tracker::find(cx, "changes-section:u").expect("unstaged section head");
        let stage_all = Tracker::find(cx, "changes-stage-all").expect("stage all button");
        let row0 = Tracker::find(cx, "change:u:counter.txt").expect("first unstaged file");
        let row1 = Tracker::find(cx, "change:u:src/file01.rs").expect("second unstaged file");
        let toggle0 = Tracker::find(cx, "change-toggle:u:counter.txt").expect("first toggle");
        let toggle1 = Tracker::find(cx, "change-toggle:u:src/file01.rs").expect("second toggle");
        let staged = Tracker::find(cx, "changes-section:s").expect("staged section head");
        let empty = Tracker::find(cx, "changes-empty:s").expect("staged empty state");

        // Every row sits strictly below the one above it (no margin-induced overlap).
        assert!(
            toggle_list.bottom() <= unstaged.top(),
            "layout toggle ({toggle_list:?}) must sit above UNSTAGED header ({unstaged:?})"
        );
        assert!(
            unstaged.bottom() <= row0.top(),
            "UNSTAGED header ({unstaged:?}) must not overlap first file row ({row0:?})"
        );
        assert!(
            stage_all.bottom() <= row0.top(),
            "Stage all ({stage_all:?}) must not overlap first file row ({row0:?})"
        );
        assert!(
            row0.bottom() <= row1.top(),
            "first file row ({row0:?}) must not overlap second file row ({row1:?})"
        );
        assert!(
            row1.bottom() <= staged.top(),
            "second file row ({row1:?}) must not overlap STAGED header ({staged:?})"
        );
        assert!(
            staged.bottom() <= empty.top(),
            "STAGED header ({staged:?}) must not overlap empty state ({empty:?})"
        );

        // Full-width flex rows: Stage all and List|Tree sit on the right, file rows match width
        // and align their stage toggles along the right edge.
        let list_width = unstaged.size.width;
        assert!(
            list_width > px(340.0),
            "section head must span list content width, got {list_width:?}"
        );
        assert!(
            (row0.size.width - list_width).abs() < px(1.0)
                && (row1.size.width - list_width).abs() < px(1.0),
            "file rows must span list width ({list_width:?}), got {:?} and {:?}",
            row0.size.width,
            row1.size.width
        );
        assert!(
            (toggle0.origin.x - toggle1.origin.x).abs() < px(1.0),
            "file row toggles must align vertically, got {:?} vs {:?}",
            toggle0.origin.x,
            toggle1.origin.x
        );
        assert!(
            stage_all.right() > unstaged.origin.x + list_width * 0.75,
            "Stage all ({stage_all:?}) must sit on the right of UNSTAGED header ({unstaged:?})"
        );
        assert!(
            toggle_tree.right() > unstaged.origin.x + list_width * 0.75,
            "List/Tree toggle ({toggle_tree:?}) must sit on the right of the pane ({unstaged:?})"
        );
        assert!(
            (row0.size.height - row1.size.height).abs() < px(1.0)
                && (row1.top() - row0.bottom()).abs() < px(1.0),
            "file rows must have uniform height and spacing: {row0:?} vs {row1:?}"
        );
    });
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `list_all_workstreams` over one worktree: the server's `item_view`, its git status read live.
fn list_of(worktree: std::path::PathBuf) -> Fetch<(), Vec<WorkstreamView>> {
    Arc::new(move |_, ()| {
        let git = hyprlayer_core::worktree::status(&worktree, "main", None, None);
        let view = serde_json::from_value(serde_json::json!({
            "item": {
                "id": "ws-test",
                "projectPath": worktree,
                "title": "Badge",
                "slug": "badge",
                "branch": "main",
                "worktreePath": worktree,
                "baseBranch": "main",
                "worktreeMode": "isolated",
                "stage": "general",
                "status": "active",
                "prNumber": null,
                "createdAt": 1_760_000_000_000.0,
                "updatedAt": 1_760_000_000_000.0,
                "archivedAt": null,
            },
            "git": git,
            "seed": null,
        }))
        .map_err(|e| UiError::from(hyprlayer_proto::WireError::protocol(e.to_string())));
        Box::pin(async move { view.map(|v| vec![v]) })
    })
}

fn live_query<T: Send + 'static>(
    fetch: Fetch<(), T>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut TestAppContext,
) -> Entity<Query<(), T>> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Query::new((), &[Topic::Workstreams], fetch, connection, io, cx))
}

/// #368: a commit made from the git CLI while its workstream was not the watched one reaches the
/// desktop as no event, so the sidebar's row keeps its diff. Opening the workstream must re-read
/// the list along with the Changes tab.
#[test]
fn opening_a_workstream_rereads_a_diff_committed_while_away() {
    let io = Io::start();
    let mut cx = TestAppContext::single();
    cx.executor().allow_parking();
    let (dir, connection) = crate::query::tests::connected_test_env(&mut cx, &io);
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    std::fs::write(repo.join("a.txt"), "one\n2\nthree\nfour\n").unwrap();

    let look = crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(look.mode, look.tokens, cx);
    });
    let workstreams = live_query(list_of(repo.clone()), &connection, &io, &mut cx);
    let sessions = live_query(
        fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
        &connection,
        &io,
        &mut cx,
    );
    let bootstrap = live_query(
        fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
        &connection,
        &io,
        &mut cx,
    );
    let settle = |cx: &mut TestAppContext| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if workstreams.read_with(cx, |q, _| q.settled()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let diff = |cx: &TestAppContext| {
        workstreams.read_with(cx, |q, _| {
            q.last()
                .map(|views| (views[0].git.additions, views[0].git.deletions))
        })
    };
    settle(&mut cx);
    assert_eq!(diff(&cx), Some((2, 1)));

    git(&repo, &["commit", "-q", "-am", "edit"]);
    settle(&mut cx);
    assert_eq!(diff(&cx), Some((2, 1)), "no event, so no read yet");

    let services = ShellServices {
        nav: WeakEntity::new_invalid(),
        connection: connection.clone(),
        io: io.clone(),
    };
    let _panel = cx.new(|cx| {
        let settings = cx.new(|cx| Settings::new(bootstrap, connection.clone(), io.clone(), cx));
        ChangesPanel::new(
            services,
            "ws-test".into(),
            false,
            workstreams.clone(),
            sessions,
            settings,
            cx,
        )
    });
    settle(&mut cx);
    assert_eq!(diff(&cx), Some((0, 0)));
    let _ = std::fs::remove_dir_all(&dir);
}
