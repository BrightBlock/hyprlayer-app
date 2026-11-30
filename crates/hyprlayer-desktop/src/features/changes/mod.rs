//! The workstream page's changes sidebar (`GitPanel`, `ChangesPanel`, `CommitsPanel`): a git
//! header with Commit, then Changes, Commits and Files. Stage, unstage and discard run only on a
//! click, and discard asks first. A folder workstream shows only Files.

mod commit;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, AppContext as _, ClickEvent, Context, Entity, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::{CommitEntry, DirEntry, GitFileEntry, WorktreeGitStatus};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{FileChangeKind, WorkstreamDoc, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::connection::Notice;
use crate::error::UiError;
use crate::features::files::diff::{At, DiffKey};
use crate::features::files::{basename, renamed_label, rpc, short_sha, FILE};
use crate::features::library::DOC;
use crate::features::session::tools::doc_title;
use crate::navigation::{Navigation, Services};
use crate::query::{fetch, Fetch, Query};
use crate::tabs::tree::TabSpec;

pub const WIDTH: f32 = 420.;
/// `list_workstream_commits` stops here.
const LISTED_COMMITS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Changes,
    Commits,
    Files,
}

impl Pane {
    fn name(self) -> &'static str {
        match self {
            Self::Changes => "changes",
            Self::Commits => "commits",
            Self::Files => "files",
        }
    }
}

type Read<K, T> = Entity<Query<K, T>>;

/// `ws.commit`'s guard. It holds until the active sessions are read after the launch, so a
/// second press reuses the new session rather than starting another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Committing {
    Starting,
    /// Released by a settled read of the sessions started after this many.
    Rereading(u64),
}

/// Per workstream, outside the panel: the panel is rebuilt whenever another workstream shows.
#[derive(Default)]
struct Commits(HashMap<String, Committing>);

impl Global for Commits {}

fn committing(ws: &str, cx: &App) -> Option<Committing> {
    cx.try_global::<Commits>()?.0.get(ws).copied()
}

fn set_committing(ws: &str, state: Option<Committing>, cx: &mut App) {
    let commits = &mut cx.default_global::<Commits>().0;
    match state {
        Some(state) => commits.insert(ws.to_string(), state),
        None => commits.remove(ws),
    };
}

/// The latest `watch_worktree` ask. One call runs at a time, so the last ask is the server's
/// watch: overlapping calls can land in either order.
#[derive(Clone, Default)]
struct Watch(Arc<Mutex<Asked>>);

#[derive(Default)]
struct Asked {
    next: Option<(Arc<RpcClient>, String)>,
    running: bool,
}

impl Global for Watch {}

impl Watch {
    fn take(&self) -> Option<(Arc<RpcClient>, String)> {
        let mut asked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let next = asked.next.take();
        asked.running = next.is_some();
        next
    }
}

/// Any workstream's guard the sessions have been read past.
fn release_commits(sessions: &Read<(), Vec<ActiveSession>>, cx: &mut App) {
    let q = sessions.read(cx);
    let (settled, fetches) = (q.settled(), q.fetches());
    let read_past =
        |c: &Committing| matches!(c, Committing::Rereading(at) if settled && fetches > *at);
    if cx
        .try_global::<Commits>()
        .is_some_and(|c| c.0.values().any(read_past))
    {
        cx.default_global::<Commits>()
            .0
            .retain(|_, c| !read_past(c));
    }
}

pub struct ChangesPanel {
    services: Services,
    pub workstream: String,
    folder: bool,
    pane: Pane,
    status: Option<Read<String, WorktreeGitStatus>>,
    docs: Option<Read<String, Vec<WorkstreamDoc>>>,
    commits: Option<Read<String, Vec<CommitEntry>>>,
    /// Read on first expand and kept.
    commit_files: BTreeMap<String, Read<(String, String), Vec<GitFileEntry>>>,
    expanded: BTreeSet<String>,
    dirs: BTreeMap<String, Read<(String, String), Vec<DirEntry>>>,
    open_dirs: BTreeSet<String>,
    discarding: bool,
    discard_error: Option<UiError>,
    sessions: Read<(), Vec<ActiveSession>>,
    _subscriptions: Vec<Subscription>,
}

/// The sidebar beside `workstream`'s panes, built on first sight so its worktree watch is armed
/// even while it is hidden.
pub fn aside(
    nav: &mut Navigation,
    workstream: &str,
    cx: &mut Context<Navigation>,
) -> Option<AnyElement> {
    let view = nav.workstream(workstream, cx)?;
    if nav
        .changes
        .as_ref()
        .is_none_or(|c| c.read(cx).workstream != workstream)
    {
        let services = cx.global::<Services>().clone();
        let folder = view.item.worktree_mode == WorktreeMode::Folder;
        let (ws, sessions) = (workstream.to_string(), nav.sessions.clone());
        nav.changes = Some(cx.new(|cx| ChangesPanel::new(services, ws, folder, sessions, cx)));
    }
    if nav.state.changes_hidden {
        return None;
    }
    let t = tokens(cx);
    let panel = nav.changes.clone()?;
    Some(
        tracked(
            "changes",
            div()
                .relative()
                .w(px(WIDTH))
                .flex_none()
                .h_full()
                .border_l_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(panel),
        )
        .into_any_element(),
    )
}

/// `view.toggleChangesSidebar`, on a workstream page.
pub fn toggle(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    if nav.route.item().is_none() {
        return;
    }
    nav.state.changes_hidden = !nav.state.changes_hidden;
    nav.save();
    cx.notify();
}

/// `ws.commit` from the shell.
pub fn commit(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    let Some(ws) = nav.route.item().map(str::to_string) else {
        return;
    };
    let Some(panel) = nav.changes.clone().filter(|p| p.read(cx).workstream == ws) else {
        return;
    };
    let reuse = commit::live_session(nav, &ws, cx);
    panel.update(cx, |p, cx| p.commit(reuse, cx));
}

/// `glyphForStatus`.
fn glyph(change: &str, t: &Tokens) -> (&'static str, gpui::Hsla) {
    if change == "conflict" {
        return ("!", t.bad);
    }
    match FileChangeKind::parse(change) {
        FileChangeKind::Added => ("+", t.ok),
        FileChangeKind::Modified => ("M", t.accent),
        FileChangeKind::Deleted => ("−", t.bad),
        FileChangeKind::Renamed => ("R", t.warn_ink),
        FileChangeKind::Copied => ("C", t.warn_ink),
        FileChangeKind::Typechange => ("T", t.warn_ink),
        FileChangeKind::Other => ("?", t.ink_dim),
    }
}

/// `docKindForPath`: the docs card lists only these.
fn doc_kind(path: &str) -> Option<&'static str> {
    let path = path.replace('\\', "/");
    if !path.ends_with(".md") {
        return None;
    }
    if path.contains("/research/") {
        Some("research")
    } else if path.contains("/plans/") || path.contains("/plan/") {
        Some("plan")
    } else if path.contains("/handoffs/") || path.contains("/handoff/") {
        Some("handoff")
    } else {
        None
    }
}

/// `formatRelativeTime`.
fn relative_time(ms: f64) -> String {
    let now = chrono::Utc::now().timestamp_millis() as f64;
    let seconds = ((now - ms) / 1000.).max(0.).floor() as u64;
    if seconds < 10 {
        return "just now".into();
    }
    if seconds < 60 {
        return format!("{seconds}s ago");
    }
    let minutes = seconds / 60;
    let token = if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 60 * 24 {
        format!("{}h", minutes / 60)
    } else {
        let days = minutes / (60 * 24);
        match days {
            0..7 => format!("{days}d"),
            7..35 => format!("{}w", days / 7),
            35..365 => format!("{}mo", days / 30),
            _ => format!("{}y", days / 365),
        }
    };
    format!("{token} ago")
}

fn entry_key(e: &GitFileEntry) -> String {
    match &e.old_path {
        Some(old) => format!("{}:{}<-{old}", e.change, e.path),
        None => format!("{}:{}", e.change, e.path),
    }
}

/// One read the panel re-renders on; its own notices decide when it is stale.
fn read<K: Clone + Send + 'static, T: Send + 'static>(
    services: &Services,
    key: K,
    fetch: Fetch<K, T>,
    subscriptions: &mut Vec<Subscription>,
    cx: &mut Context<ChangesPanel>,
) -> Read<K, T> {
    let (connection, io) = (services.connection.clone(), services.io.clone());
    let query = cx.new(|cx| Query::new(key, &[], fetch, connection, io, cx));
    subscriptions.push(cx.observe(&query, |_, _, cx| cx.notify()));
    query
}

/// `treeIndent(depth, base)`.
fn indent(depth: usize, base: f32) -> gpui::Pixels {
    px(base + depth as f32 * 14.)
}

impl ChangesPanel {
    fn new(
        services: Services,
        workstream: String,
        folder: bool,
        sessions: Read<(), Vec<ActiveSession>>,
        cx: &mut Context<Self>,
    ) -> Self {
        release_commits(&sessions, cx);
        let mut subscriptions = vec![
            cx.subscribe(&services.connection, Self::on_notice),
            cx.observe(&sessions, |_, q, cx| release_commits(&q, cx)),
            cx.observe_global::<Commits>(|_, cx| cx.notify()),
        ];
        let (status, docs) =
            if folder {
                (None, None)
            } else {
                let status = fetch(|c: Arc<RpcClient>, ws: String| async move {
                    c.worktree_git_status(ws).await
                });
                let docs = fetch(|c: Arc<RpcClient>, ws: String| async move {
                    c.list_workstream_docs(ws).await
                });
                (
                    Some(read(
                        &services,
                        workstream.clone(),
                        status,
                        &mut subscriptions,
                        cx,
                    )),
                    Some(read(
                        &services,
                        workstream.clone(),
                        docs,
                        &mut subscriptions,
                        cx,
                    )),
                )
            };
        let mut this = Self {
            services,
            workstream,
            folder,
            pane: if folder { Pane::Files } else { Pane::Changes },
            status,
            docs,
            commits: None,
            commit_files: BTreeMap::new(),
            expanded: BTreeSet::new(),
            dirs: BTreeMap::new(),
            open_dirs: BTreeSet::new(),
            discarding: false,
            discard_error: None,
            sessions,
            _subscriptions: subscriptions,
        };
        this.watch(cx);
        if folder {
            this.open_dir(String::new(), cx);
        }
        this
    }

    /// The server keeps one watch per connection, and a new connection starts with none.
    fn watch(&self, cx: &mut App) {
        let Some(client) = self.services.connection.read(cx).client() else {
            return;
        };
        let watch = cx.default_global::<Watch>().clone();
        {
            let mut asked = watch.0.lock().unwrap_or_else(PoisonError::into_inner);
            asked.next = Some((client, self.workstream.clone()));
            if std::mem::replace(&mut asked.running, true) {
                return;
            }
        }
        self.services.io.handle().spawn(async move {
            while let Some((client, ws)) = watch.take() {
                if let Err(e) = client.watch_worktree(Some(ws)).await {
                    log::warn!("watch_worktree: {}: {}", e.code, e.message);
                }
            }
        });
    }

    fn on_notice(
        &mut self,
        _: Entity<crate::connection::Connection>,
        notice: &Notice,
        cx: &mut Context<Self>,
    ) {
        let Notice::Runtime(event) = notice else {
            if matches!(notice, Notice::Connected) {
                self.watch(cx);
            }
            return;
        };
        match &**event {
            RuntimeEvent::WorktreeChanged { workstream_id }
                if *workstream_id == self.workstream =>
            {
                self.refresh(cx);
                // `invalidateWorktreeGit` re-reads the lists' ahead, behind and dirty counts too.
                if let Some(nav) = self.services.nav.upgrade() {
                    let lists = nav.read(cx).workstreams.clone();
                    lists.update(cx, |q, cx| q.invalidate(cx));
                }
            }
            RuntimeEvent::ThoughtsIndexUpdated { .. } | RuntimeEvent::DocStateChanged { .. } => {
                if let Some(docs) = &self.docs {
                    docs.update(cx, |q, cx| q.invalidate(cx));
                }
            }
            _ => {}
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(q) = self.status.clone() {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        if let Some(q) = self.commits.clone() {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        let dirs: Vec<_> = self.dirs.values().cloned().collect();
        for q in dirs {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    fn view(&self, cx: &App) -> Option<WorkstreamView> {
        self.services
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).workstream(&self.workstream, cx))
    }

    fn git_status(&self, cx: &App) -> Option<WorktreeGitStatus> {
        self.status.as_ref()?.read(cx).last().cloned()
    }

    fn changed(&self, cx: &App) -> usize {
        self.git_status(cx)
            .map_or(0, |s| s.staged.len() + s.unstaged.len())
    }

    fn open_tab(&self, spec: TabSpec, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| {
                n.tabs(&ws).open(spec);
                n.save();
                cx.notify();
            });
        }
    }

    fn open_diff(&self, key: DiffKey, cx: &mut Context<Self>) {
        self.open_tab(key.spec(), cx);
    }

    fn show(&mut self, pane: Pane, cx: &mut Context<Self>) {
        self.pane = pane;
        match pane {
            Pane::Commits if self.commits.is_none() => {
                let commits = fetch(|c: Arc<RpcClient>, ws: String| async move {
                    c.list_workstream_commits(ws).await
                });
                let ws = self.workstream.clone();
                self.commits = Some(read(
                    &self.services,
                    ws,
                    commits,
                    &mut self._subscriptions,
                    cx,
                ));
            }
            Pane::Files if !self.open_dirs.contains("") => self.open_dir(String::new(), cx),
            _ => {}
        }
        cx.notify();
    }

    fn open_dir(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.open_dirs.insert(path.clone()) {
            self.open_dirs.remove(&path);
            cx.notify();
            return;
        }
        if !self.dirs.contains_key(&path) {
            let list = fetch(
                |c: Arc<RpcClient>, (ws, path): (String, String)| async move {
                    c.worktree_list_dir(ws, path).await
                },
            );
            let key = (self.workstream.clone(), path.clone());
            let query = read(&self.services, key, list, &mut self._subscriptions, cx);
            self.dirs.insert(path, query);
        }
        cx.notify();
    }

    fn expand(&mut self, sha: String, cx: &mut Context<Self>) {
        if !self.expanded.insert(sha.clone()) {
            self.expanded.remove(&sha);
            cx.notify();
            return;
        }
        if !self.commit_files.contains_key(&sha) {
            let files = fetch(
                |c: Arc<RpcClient>, (ws, sha): (String, String)| async move {
                    c.worktree_commit_files(ws, sha).await
                },
            );
            let key = (self.workstream.clone(), sha.clone());
            let query = read(&self.services, key, files, &mut self._subscriptions, cx);
            self.commit_files.insert(sha, query);
        }
        cx.notify();
    }

    /// Stage or unstage `paths`, then re-read the status.
    fn git(
        &mut self,
        stage: bool,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let ws = self.workstream.clone();
        rpc(
            self,
            &self.services.clone(),
            move |c| async move {
                if stage {
                    c.worktree_stage(ws, paths).await
                } else {
                    c.worktree_unstage(ws, paths).await
                }
            },
            |this, result, _, cx| this.settled(result, cx),
            window,
            cx,
        );
    }

    fn settled(&mut self, result: Result<(), UiError>, cx: &mut Context<Self>) {
        if let Err(e) = result {
            self.toast(&e, cx);
        }
        self.refresh(cx);
    }

    /// `ConfirmDialog` "Discard changes?", which stays open on a failure.
    fn confirm_discard(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_error = None;
        let panel = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let t = tokens(cx);
            let (busy, error) = {
                let p = panel.read(cx);
                (p.discarding, p.discard_error.clone())
            };
            let discard = {
                let (panel, path) = (panel.clone(), path.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    panel.update(cx, |p, cx| p.discard(path.clone(), window, cx));
                }
            };
            sized(dialog, Size::Md)
                .title("Discard changes?")
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child("Discard working-tree changes to ")
                        .child(div().text_color(t.ink).child(basename(&path).to_string()))
                        .child("? This cannot be undone."),
                )
                .children(error.map(|e| {
                    tracked(
                        "discard-error",
                        div().relative().typed(Type::Ui).text_color(t.bad_ink),
                    )
                    .child(e.message)
                }))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(tracked(
                            "discard-cancel",
                            button("discard-cancel", "Cancel", Variant::Subtle, cx).on_click(
                                move |_, window, cx| {
                                    if !busy {
                                        window.close_dialog(cx)
                                    }
                                },
                            ),
                        ))
                        .child(tracked(
                            "discard-confirm",
                            button("discard-confirm", "Discard", Variant::Danger, cx)
                                .when(busy, |b| b.opacity(0.6))
                                .when(!busy, |b| b.on_click(discard)),
                        )),
                )
        });
    }

    fn discard(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.discarding {
            return;
        }
        self.discarding = true;
        cx.notify();
        let ws = self.workstream.clone();
        rpc(
            self,
            &self.services.clone(),
            move |c| async move { c.worktree_discard(ws, vec![path]).await },
            |this, result, window, cx| {
                this.discarding = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        this.refresh(cx);
                    }
                    Err(e) => this.discard_error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// Inert with nothing to commit or a start in flight. The start runs off the panel, so a
    /// rebuilt panel can't strand its guard.
    fn commit(&mut self, reuse: Option<String>, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        if self.folder || committing(&ws, cx).is_some() || self.changed(cx) == 0 {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(
                &UiError {
                    code: "server_disconnected".into(),
                    message: "Not connected to the Hyprlayer server.".into(),
                    remedy: None,
                },
                cx,
            );
            return;
        };
        set_committing(&ws, Some(Committing::Starting), cx);
        let (nav, sessions) = (self.services.nav.clone(), self.sessions.clone());
        let started = self
            .services
            .io
            .spawn(commit::start(client, ws.clone(), reuse));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            let started = match started {
                Ok(started) => started,
                Err(e) => {
                    cx.update(|cx| {
                        set_committing(&ws, None, cx);
                        let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                    });
                    return;
                }
            };
            let _ = nav.update(cx, |n, cx| {
                n.select_agent_tab(&ws, &started.session, "Commit", cx)
            });
            let launched = started.launched.await;
            cx.update(|cx| {
                if let Ok(Err(e)) = launched {
                    let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                }
                let at = sessions.read(cx).fetches();
                set_committing(&ws, Some(Committing::Rereading(at)), cx);
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
    }

    fn toast(&self, error: &UiError, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| n.fail(error, cx));
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        let status = self.git_status(cx);
        let rows = |side: fn(&WorktreeGitStatus) -> &Vec<GitFileEntry>| {
            status
                .as_ref()
                .map(|s| side(s).iter().map(entry_key).collect::<Vec<_>>())
        };
        let commits = self
            .commits
            .as_ref()
            .and_then(|q| q.read(cx).last().cloned())
            .map(|list| {
                list.iter()
                    .map(|c| {
                        let files = self
                            .expanded
                            .contains(&c.sha)
                            .then(|| self.commit_files.get(&c.sha))
                            .flatten()
                            .and_then(|q| q.read(cx).last().cloned())
                            .map(|f| f.iter().map(entry_key).collect::<Vec<_>>());
                        json!({ "sha": c.sha, "subject": c.subject, "files": files })
                    })
                    .collect::<Vec<_>>()
            });
        let dirs: serde_json::Map<String, Value> = self
            .open_dirs
            .iter()
            .filter_map(|d| {
                let list = self.dirs.get(d)?.read(cx).last()?;
                let names: Vec<&str> = list.iter().map(|e| e.path.as_str()).collect();
                Some((d.clone(), json!(names)))
            })
            .collect();
        json!({
            "workstream": self.workstream,
            "folder": self.folder,
            "pane": self.pane.name(),
            "unstaged": rows(|s| &s.unstaged),
            "staged": rows(|s| &s.staged),
            "docs": self.docs.as_ref().and_then(|q| q.read(cx).last()).map(|d| {
                d.iter().map(|d| d.doc_path.clone()).collect::<Vec<_>>()
            }),
            "commits": commits,
            "dirs": dirs,
            "committing": committing(&self.workstream, cx).map(|c| match c {
                Committing::Starting => "starting",
                Committing::Rereading(_) => "rereading",
            }),
            "discarding": self.discarding,
        })
    }
}

impl ChangesPanel {
    fn render_header(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.folder {
            return None;
        }
        let t = tokens(cx);
        let view = self.view(cx)?;
        let base = view
            .item
            .base_branch
            .strip_prefix("origin/")
            .unwrap_or(&view.item.base_branch)
            .to_string();
        let detached = view.git.exists && view.git.branch.is_none();
        let branch = view.git.branch.clone().unwrap_or(view.item.branch.clone());
        let (ahead, behind) = (view.git.base.ahead, view.git.base.behind);
        let changed = self.changed(cx);
        let count = |n: u32, sign: &str, on: gpui::Hsla| {
            div()
                .text_color(if n > 0 { on } else { t.ink_dim.opacity(0.6) })
                .child(format!("{sign}{n}"))
        };
        let branch_row = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .typed(Type::Meta)
            .child(
                div()
                    .text_color(if detached { t.warn_ink } else { t.ok })
                    .child(icon(Key::Branch, IconSize::Xs)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.ink)
                    .child(if detached {
                        "detached HEAD".to_string()
                    } else {
                        branch
                    }),
            )
            .child(div().text_color(t.ink_dim).child("→"))
            .child(div().text_color(t.ink).child(base.clone()));
        let commit = (changed > 0).then(|| {
            let busy = committing(&self.workstream, cx).is_some();
            tracked(
                "changes-commit",
                button(
                    "changes-commit",
                    format!("Commit · {changed}"),
                    Variant::Subtle,
                    cx,
                )
                .w_full()
                .h(px(36.0))
                .when(busy, |b| b.opacity(0.6))
                .when(!busy, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        let reuse =
                            this.services.nav.upgrade().and_then(|n| {
                                commit::live_session(n.read(cx), &this.workstream, cx)
                            });
                        this.commit(reuse, cx);
                    }))
                }),
            )
        });
        Some(
            div()
                .flex_none()
                .border_b_1()
                .border_color(t.edge)
                .child(
                    div()
                        .h(px(36.0))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().typed(Type::Label).text_color(t.ink_dim).child("GIT"))
                        .child(tracked(
                            "changes-ahead-behind",
                            div()
                                .relative()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .typed(Type::Meta)
                                .child(count(ahead, "↑", t.accent))
                                .child(count(behind, "↓", t.warn_ink))
                                .child(
                                    div()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(format!("vs {base}")),
                                ),
                        )),
                )
                .child(
                    div()
                        .px(px(12.0))
                        .pb(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(branch_row)
                        .when(detached, |el| {
                            el.child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.warn_ink)
                                    .child("HEAD is detached (rebase or bisect in progress)"),
                            )
                        })
                        .children(commit),
                )
                .into_any_element(),
        )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let panes: &[Pane] = if self.folder {
            &[Pane::Files]
        } else {
            &[Pane::Changes, Pane::Commits, Pane::Files]
        };
        let tabs = panes.iter().map(|&pane| {
            let id = format!("changes-pane:{}", pane.name());
            let on = self.pane == pane;
            let label = match pane {
                Pane::Changes => "Changes",
                Pane::Commits => "Commits",
                Pane::Files => "Files",
            };
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .typed(Type::Ui)
                    .cursor_pointer()
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |el| el.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(pane, cx)))
                    .child(label),
            )
        });
        div()
            .h(px(36.0))
            .flex_none()
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(t.edge)
            .child(div().flex().items_center().gap(px(4.0)).children(tabs))
            .when(self.pane == Pane::Changes, |el| {
                el.child(
                    div()
                        .px(px(6.0))
                        .rounded(px(3.0))
                        .bg(t.panel_2)
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(self.changed(cx).to_string()),
                )
            })
    }

    fn card(title: &'static str, body: String, t: &Tokens) -> AnyElement {
        div()
            .rounded(px(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(px(12.0))
            .child(div().typed(Type::Body).text_color(t.ink).child(title))
            .child(
                div()
                    .mt(px(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(body),
            )
            .into_any_element()
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let mut out = Vec::new();
        let docs: Vec<(String, &'static str)> = self
            .docs
            .as_ref()
            .and_then(|q| q.read(cx).last().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|d| doc_kind(&d.doc_path).map(|k| (d.doc_path, k)))
            .collect();
        if !docs.is_empty() {
            let rows = docs.into_iter().map(|(path, kind)| {
                let id = format!("changes-doc:{path}");
                let spec = TabSpec {
                    kind: DOC.into(),
                    key: Some(path.clone()),
                    title: doc_title(&path),
                };
                tracked(
                    id.clone(),
                    row(SharedString::from(id), Tier::Compact, cx)
                        .gap(px(8.0))
                        .child(icon(Key::Doc, IconSize::Xs))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Ui)
                                .text_color(t.ink)
                                .child(spec.title.clone()),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .rounded(px(3.0))
                                .bg(t.panel)
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child(kind),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx)),
                        ),
                )
            });
            out.push(
                div()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .p(px(8.0))
                    .child(
                        div()
                            .px(px(4.0))
                            .pb(px(6.0))
                            .typed(Type::Ui)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink_dim)
                            .child("Documents"),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }
        let Some(query) = &self.status else {
            return out;
        };
        let query = query.read(cx);
        let Some(status) = query.last().cloned() else {
            out.push(match query.error() {
                Some(e) => div()
                    .typed(Type::Body)
                    .text_color(t.bad_ink)
                    .child(e.message.clone())
                    .into_any_element(),
                None => div()
                    .typed(Type::Ui)
                    .text_color(t.ink_4)
                    .child("Loading…")
                    .into_any_element(),
            });
            return out;
        };
        if status.staged.is_empty() && status.unstaged.is_empty() {
            out.push(Self::card(
                "No changes yet",
                "Edits in this workstream's worktree show up here.".into(),
                &t,
            ));
            return out;
        }
        out.push(self.section(false, &status.unstaged, cx));
        out.push(self.section(true, &status.staged, cx));
        out
    }

    fn section(
        &self,
        staged: bool,
        entries: &[GitFileEntry],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let (title, all_label, all_id) = if staged {
            ("STAGED", "Unstage all", "changes-unstage-all")
        } else {
            ("UNSTAGED", "Stage all", "changes-stage-all")
        };
        let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        let head = div()
            .mb(px(4.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(format!("{title} {}", entries.len())),
            )
            .when(!entries.is_empty(), |el| {
                el.child(tracked(
                    all_id,
                    div()
                        .id(all_id)
                        .relative()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.git(!staged, paths.clone(), window, cx)
                        }))
                        .child(all_label),
                ))
            });
        let rows: Vec<AnyElement> = if entries.is_empty() {
            vec![div()
                .px(px(4.0))
                .pb(px(4.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim.opacity(0.7))
                .child("Nothing here.")
                .into_any_element()]
        } else {
            entries
                .iter()
                .map(|e| self.file_row(e, staged, cx))
                .collect()
        };
        div().child(head).children(rows).into_any_element()
    }

    fn file_row(&self, entry: &GitFileEntry, staged: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change:{side}:{}", entry.path);
        let toggle_id = format!("change-toggle:{side}:{}", entry.path);
        let group = SharedString::from(format!("{id}-row"));
        let (sign, color) = glyph(&entry.change, &t);
        let label = renamed_label(&entry.path, entry.old_path.as_deref(), false);
        let at = if staged { At::Staged } else { At::Working };
        let key = DiffKey {
            at,
            path: entry.path.clone(),
        };
        let path = entry.path.clone();
        let panel = cx.entity();
        let toggle = {
            let path = path.clone();
            tracked(
                toggle_id.clone(),
                div()
                    .id(SharedString::from(toggle_id))
                    .relative()
                    .size(px(20.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .text_color(t.ink_dim)
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .hover(move |s| s.bg(t.edge.opacity(0.7)).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.git(!staged, vec![path.clone()], window, cx)
                    }))
                    .child(icon(
                        if staged { Key::ArrowUp } else { Key::ArrowDown },
                        IconSize::Sm,
                    )),
            )
        };
        let menu_key = key.clone();
        let el = row(SharedString::from(id.clone()), Tier::Compact, cx)
            .group(group)
            .gap(px(8.0))
            .pl(indent(0, 6.))
            .pr(px(4.0))
            .child(
                div()
                    .w(px(12.0))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .typed(Type::Meta)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .child(label),
            )
            .child(toggle)
            .on_click(cx.listener(move |this, _, _, cx| this.open_diff(key.clone(), cx)))
            .context_menu(move |menu, _, _| {
                let item = |id: &'static str, label: &'static str| {
                    PopupMenuItem::element(move |_, _| tracked(id, div().relative().child(label)))
                };
                let (p1, p2, p3) = (panel.clone(), panel.clone(), panel.clone());
                let (path1, path2) = (path.clone(), path.clone());
                let key = menu_key.clone();
                let menu = menu
                    .item(
                        item(
                            "change-menu:toggle",
                            if staged { "Unstage" } else { "Stage" },
                        )
                        .on_click(move |_, window, cx| {
                            p1.update(cx, |p, cx| p.git(!staged, vec![path1.clone()], window, cx))
                        }),
                    )
                    .item(
                        item("change-menu:diff", "Open diff").on_click(move |_, _, cx| {
                            p2.update(cx, |p, cx| p.open_diff(key.clone(), cx))
                        }),
                    );
                if staged {
                    return menu;
                }
                menu.item(item("change-menu:discard", "Discard changes…").on_click(
                    move |_, window, cx| {
                        p3.update(cx, |p, cx| p.confirm_discard(path2.clone(), window, cx))
                    },
                ))
            });
        tracked(id, el).into_any_element()
    }

    fn render_commits(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(query) = &self.commits else {
            return Vec::new();
        };
        let query = query.read(cx);
        let Some(commits) = query.last().cloned() else {
            let note = match query.error() {
                Some(e) => e.message.clone(),
                None => "Loading…".into(),
            };
            return vec![div()
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child(note)
                .into_any_element()];
        };
        let base = self.view(cx).map(|v| v.item.base_branch);
        if commits.is_empty() {
            let base = base.unwrap_or_else(|| "its base branch".into());
            return vec![Self::card(
                "No commits yet",
                format!("Commits this workstream adds on top of {base} show up here."),
                &t,
            )];
        }
        let mut out: Vec<AnyElement> = commits.iter().map(|c| self.commit_row(c, cx)).collect();
        let total = self.view(cx).map(|v| v.git.base.ahead as usize);
        if commits.len() == LISTED_COMMITS && total.is_some_and(|n| n > LISTED_COMMITS) {
            out.push(
                div()
                    .px(px(6.0))
                    .py(px(8.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(format!(
                        "Showing the newest {LISTED_COMMITS} of {} commits. git log {}..HEAD lists the rest.",
                        total.unwrap_or_default(),
                        base.unwrap_or_else(|| "<base>".into())
                    ))
                    .into_any_element(),
            );
        }
        out
    }

    fn commit_row(&self, commit: &CommitEntry, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.expanded.contains(&commit.sha);
        let id = format!("commit:{}", commit.sha);
        let sha = commit.sha.clone();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(px(8.0))
                .pl(px(6.0))
                .child(icon(
                    if open {
                        Key::ChevronDown
                    } else {
                        Key::ChevronRight
                    },
                    IconSize::Xs,
                ))
                .child(
                    div()
                        .flex_none()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(short_sha(&commit.sha).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink)
                        .child(commit.subject.clone()),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.expand(sha.clone(), cx))),
        );
        let meta = div()
            .pl(px(26.0))
            .pb(px(4.0))
            .flex()
            .gap(px(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(commit.author.clone())
            .child("·")
            .child(relative_time(commit.time_ms));
        let files: Vec<AnyElement> = if open {
            let query = self.commit_files.get(&commit.sha).map(|q| q.read(cx));
            match query.and_then(|q| q.last().cloned()) {
                Some(files) if files.is_empty() => vec![div()
                    .pl(px(26.0))
                    .pb(px(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("No files changed.")
                    .into_any_element()],
                Some(files) => files
                    .iter()
                    .map(|f| self.commit_file(&commit.sha, f, cx))
                    .collect(),
                None => vec![div()
                    .pl(px(26.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_4)
                    .child("Loading…")
                    .into_any_element()],
            }
        } else {
            Vec::new()
        };
        div()
            .child(head)
            .child(meta)
            .children(files)
            .into_any_element()
    }

    fn commit_file(&self, sha: &str, entry: &GitFileEntry, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = format!("commit-file:{sha}:{}", entry.path);
        let (sign, color) = glyph(&entry.change, &t);
        let key = DiffKey {
            at: At::Commit(sha.to_string()),
            path: entry.path.clone(),
        };
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(px(8.0))
                .pl(px(26.0))
                .child(
                    div()
                        .w(px(12.0))
                        .flex_none()
                        .typed(Type::Meta)
                        .text_color(color)
                        .child(sign),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(renamed_label(&entry.path, entry.old_path.as_deref(), false)),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.open_diff(key.clone(), cx))),
        )
        .into_any_element()
    }

    fn render_dir(
        &self,
        path: &str,
        depth: usize,
        cx: &mut Context<Self>,
        out: &mut Vec<AnyElement>,
    ) {
        let t = tokens(cx);
        let Some(query) = self.dirs.get(path) else {
            return;
        };
        let query = query.read(cx);
        let Some(entries) = query.last().cloned() else {
            let note = query
                .error()
                .map_or("Loading…".to_string(), |e| e.message.clone());
            out.push(
                div()
                    .pl(indent(depth, 8.))
                    .py(px(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_4)
                    .child(note)
                    .into_any_element(),
            );
            return;
        };
        for entry in entries {
            if entry.is_dir {
                let open = self.open_dirs.contains(&entry.path);
                let id = format!("files-dir:{}", entry.path);
                let dir = entry.path.clone();
                out.push(
                    tracked(
                        id.clone(),
                        row(SharedString::from(id), Tier::Compact, cx)
                            .gap(px(6.0))
                            .pl(indent(depth, 8.))
                            .child(icon(
                                if open {
                                    Key::ChevronDown
                                } else {
                                    Key::ChevronRight
                                },
                                IconSize::Xs,
                            ))
                            .child(
                                div()
                                    .text_color(t.brand)
                                    .child(icon(Key::Folder, IconSize::Xs)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim)
                                    .child(entry.name.clone()),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_dir(dir.clone(), cx)),
                            ),
                    )
                    .into_any_element(),
                );
                if open {
                    self.render_dir(&entry.path, depth + 1, cx, out);
                }
            } else {
                let id = format!("files-file:{}", entry.path);
                let spec = TabSpec {
                    kind: FILE.into(),
                    key: Some(entry.path.clone()),
                    title: entry.name.clone(),
                };
                out.push(
                    tracked(
                        id.clone(),
                        row(SharedString::from(id), Tier::Compact, cx)
                            .gap(px(8.0))
                            .pl(indent(depth + 1, 8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Meta)
                                    .text_color(t.ink)
                                    .child(entry.name.clone()),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx)),
                            ),
                    )
                    .into_any_element(),
                );
            }
        }
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.pane {
            Pane::Changes => self.render_changes(cx),
            Pane::Commits => vec![div().children(self.render_commits(cx)).into_any_element()],
            Pane::Files => {
                let mut out = Vec::new();
                self.render_dir("", 0, cx, &mut out);
                vec![div().children(out).into_any_element()]
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.render_header(cx))
            .child(self.render_tabs(cx))
            .child(
                div()
                    .id("changes-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .children(body),
            )
    }
}
