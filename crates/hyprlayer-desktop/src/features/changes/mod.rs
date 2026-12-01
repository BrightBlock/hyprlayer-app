//! The workstream page's changes sidebar (`GitPanel`, `ChangesPanel`, `CommitsPanel`): a git
//! header with Commit and Ship, then Changes, Commits and Files. Stage, unstage and discard run only on a
//! click, and discard asks first. A folder workstream shows only Files.

mod commit;
pub mod ship;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, FontWeight, Global,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::gitops::{CommitEntry, DirEntry, GitFileEntry, WorktreeGitStatus};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::PrLookup;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{FileChangeKind, Session, Stage, WorkstreamDoc, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, PROSE};
use serde_json::{json, Value};

use crate::connection::Notice;
use crate::error::UiError;
use crate::features::files::diff::{At, DiffKey};
use crate::features::files::{basename, renamed_label, rpc, short_sha, FILE};
use crate::features::library::DOC;
use crate::features::session::tools::doc_title;
use crate::features::session::transcript::harness_label;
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
    pr: Option<Read<String, PrLookup>>,
    /// Read when the ship check opens, as `useReview` is.
    review: Option<Read<String, ReviewView>>,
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
    // `review=files` takes the sidebar's place too.
    let reviewing = nav
        .state
        .tabs
        .get(workstream)
        .and_then(|t| t.active_tab())
        .is_some_and(|t| t.spec.kind == crate::features::review::KIND);
    if nav.state.changes_hidden || reviewing {
        return None;
    }
    let t = tokens(cx);
    let panel = nav.changes.clone()?;
    Some(
        tracked(
            "changes",
            div()
                .relative()
                .w(zpx(WIDTH))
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

/// The shown workstream's panel.
fn shown(nav: &Navigation, cx: &App) -> Option<Entity<ChangesPanel>> {
    let ws = nav.route.item()?;
    nav.changes.clone().filter(|p| p.read(cx).workstream == ws)
}

/// `ws.ship` from the shell.
pub fn ship(nav: &mut Navigation, window: &mut Window, cx: &mut Context<Navigation>) {
    if let Some(panel) = shown(nav, cx) {
        // The check reads Navigation, which this action is updating.
        window.defer(cx, move |window, cx| {
            panel.update(cx, |p, cx| p.ship_check(window, cx))
        });
    }
}

/// The ready card's and the review header's Ship: `workstream`'s gate and its check.
pub fn ship_for(workstream: &str, cx: &App) -> Option<(Entity<ChangesPanel>, ship::Gate)> {
    let nav = cx.try_global::<Services>()?.nav.upgrade()?;
    let panel = nav.read(cx).changes.clone()?;
    let gate = panel
        .read(cx)
        .ship_gate(cx)
        .filter(|_| panel.read(cx).workstream == workstream)?;
    Some((panel, gate))
}

/// `ws.commit` from the shell.
pub fn commit(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    let Some(panel) = shown(nav, cx) else {
        return;
    };
    let reuse = commit::live_session(nav, &panel.read(cx).workstream, cx);
    panel.update(cx, |p, cx| p.commit(reuse, cx));
}

/// `glyphForStatus`.
fn glyph(change: &str, t: &Tokens) -> (&'static str, gpui::Hsla) {
    match change {
        "conflict" => ("!", t.bad),
        change => match FileChangeKind::parse(change) {
            FileChangeKind::Added => ("+", t.ok),
            FileChangeKind::Modified => ("M", t.accent),
            FileChangeKind::Deleted => ("−", t.bad),
            FileChangeKind::Renamed => ("R", t.warn_ink),
            FileChangeKind::Copied => ("C", t.warn_ink),
            FileChangeKind::Typechange => ("T", t.warn_ink),
            FileChangeKind::Other => ("?", t.ink_dim),
        },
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
    let minutes = seconds / 60;
    let token = if seconds < 60 {
        format!("{seconds}s")
    } else if minutes < 60 {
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
fn indent(depth: usize, base: f32) -> gpui::Rems {
    zpx(base + depth as f32 * 14.)
}

fn spanned(before: &str, part: &str, after: &str) -> (String, Range<usize>) {
    let at = before.len();
    (format!("{before}{part}{after}"), at..at + part.len())
}

fn mono(before: &str, part: &str, after: &str) -> StyledText {
    let (text, at) = spanned(before, part, after);
    StyledText::new(text).with_font_family_overrides([(at, fonts::MONO.into())])
}

/// `GitPanel`'s Commit and Ship buttons.
fn git_button(
    id: &'static str,
    key: Key,
    label: impl Into<SharedString>,
    primary: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (bg, ink, hover) = if primary {
        (t.accent, t.accent_ink, t.accent_hover)
    } else {
        (t.panel_2, t.ink, t.edge.opacity(0.5))
    };
    div()
        .id(id)
        .relative()
        .flex_1()
        .h(zpx(36.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .rounded(zpx(6.0))
        .when(!primary, |b| b.border_1().border_color(t.edge))
        .bg(bg)
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(key, IconSize::Md))
        .child(label.into())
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
            cx.observe_global::<ship::Shipping>(|_, cx| cx.notify()),
        ];
        let pr = (!folder).then(|| {
            let lookup =
                fetch(
                    |c: Arc<RpcClient>, ws: String| async move { c.workstream_pr_status(ws).await },
                );
            read(
                &services,
                workstream.clone(),
                lookup,
                &mut subscriptions,
                cx,
            )
        });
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
            pr,
            review: None,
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
        match notice {
            Notice::Connected => self.watch(cx),
            Notice::Runtime(event) => self.on_event(event, cx),
            _ => {}
        }
    }

    fn on_event(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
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
            RuntimeEvent::PrStatusChanged { workstream_id, .. }
                if *workstream_id == self.workstream =>
            {
                if let Some(q) = &self.pr {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
            }
            RuntimeEvent::ReviewChanged { workstream_id } if *workstream_id == self.workstream => {
                if let Some(q) = &self.review {
                    q.update(cx, |q, cx| q.invalidate(cx));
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
        if let Some(q) = &self.status {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        if let Some(q) = &self.commits {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        for q in self.dirs.values() {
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

    fn active<'a>(&self, cx: &'a App) -> impl Iterator<Item = &'a Session> {
        let ws = self.workstream.clone();
        self.sessions
            .read(cx)
            .current(cx)
            .into_iter()
            .flatten()
            .filter(move |a| a.workstream.id == ws)
            .map(|a| &a.session)
    }

    fn implement<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        ship::newest(self.active(cx), Stage::Implement)
    }

    /// Ship for this git workstream; `None` for a folder or before the lists load.
    pub fn ship_gate(&self, cx: &App) -> Option<ship::Gate> {
        let view = self.view(cx).filter(|_| !self.folder)?;
        let busy = ship::shipping(&self.workstream, cx)
            || ship::newest(self.active(cx), Stage::Ship)
                .is_some_and(|s| s.working && !is_terminal(s.state));
        Some(ship::gate(
            &view,
            self.changed(cx),
            self.pr.as_ref().and_then(|q| q.read(cx).last()),
            self.implement(cx),
            busy,
        ))
    }

    /// `actionAgentDefaults(settings).harness`, as the Ship check names it.
    fn ship_harness(&self, cx: &App) -> &'static str {
        let settings = self
            .services
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).settings_store.read(cx).view());
        harness_label(settings.and_then(|s| commit::launch_opts(&s).harness))
    }

    /// `doShip`: the Ship check, when Ship is ready.
    pub fn ship_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ship_gate(cx).is_some_and(|g| g.ready && !g.shipping) {
            return;
        }
        match &self.review {
            Some(q) => q.update(cx, |q, cx| q.invalidate(cx)),
            None => {
                let get =
                    fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await });
                self.review = Some(read(
                    &self.services,
                    self.workstream.clone(),
                    get,
                    &mut self._subscriptions,
                    cx,
                ));
            }
        }
        ship::open_check(cx.entity(), window, cx);
    }

    /// `shipWorkstream`: a working Ship session is only focused; an idle one is ended for a fresh one.
    fn ship_now(&mut self, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        if ship::shipping(&ws, cx) {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(&UiError::disconnected(), cx);
            return;
        };
        let nav = self.services.nav.clone();
        let live = ship::newest(self.active(cx), Stage::Ship)
            .filter(|s| !is_terminal(s.state))
            .map(|s| match s.working {
                true => ship::Live::Busy(s.id.clone()),
                false => ship::Live::Idle(s.id.clone()),
            });
        let idle = match live {
            Some(ship::Live::Busy(session)) => {
                let _ = nav.update(cx, |n, cx| n.select_agent_tab(&ws, &session, "Ship", cx));
                return;
            }
            Some(ship::Live::Idle(session)) => Some(session),
            None => None,
        };
        ship::set_shipping(&ws, true, cx);
        let sessions = self.sessions.clone();
        let started = self
            .services
            .io
            .spawn(ship::start(client, ws.clone(), idle));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            let launched = match started {
                Ok(started) => {
                    let _ = nav.update(cx, |n, cx| {
                        n.select_agent_tab(&ws, &started.session, "Ship", cx)
                    });
                    started.launched.await.unwrap_or(Ok(()))
                }
                Err(e) => Err(e),
            };
            cx.update(|cx| {
                if let Err(e) = launched {
                    let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                }
                ship::set_shipping(&ws, false, cx);
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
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
        if !self.open_dirs.remove(&path) {
            self.open_dirs.insert(path.clone());
            let key = (self.workstream.clone(), path.clone());
            self.dirs.entry(path).or_insert_with(|| {
                let list = fetch(
                    |c: Arc<RpcClient>, (ws, path): (String, String)| async move {
                        c.worktree_list_dir(ws, path).await
                    },
                );
                read(&self.services, key, list, &mut self._subscriptions, cx)
            });
        }
        cx.notify();
    }

    fn expand(&mut self, sha: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&sha) {
            self.expanded.insert(sha.clone());
            let key = (self.workstream.clone(), sha.clone());
            self.commit_files.entry(sha).or_insert_with(|| {
                let files = fetch(
                    |c: Arc<RpcClient>, (ws, sha): (String, String)| async move {
                        c.worktree_commit_files(ws, sha).await
                    },
                );
                read(&self.services, key, files, &mut self._subscriptions, cx)
            });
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
        window.open_dialog(cx, move |dialog, window, cx| {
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
            let (text, name) = spanned(
                "Discard working-tree changes to ",
                basename(&path),
                "? This cannot be undone.",
            );
            let ink = HighlightStyle {
                color: Some(t.ink),
                ..Default::default()
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("Discard changes?"))
                .child(
                    div().typed(Type::Body).text_color(t.ink_dim).child(
                        StyledText::new(text)
                            .with_highlights([(name.clone(), ink)])
                            .with_font_family_overrides([(name, fonts::MONO.into())]),
                    ),
                )
                .children(error.map(|e| {
                    tracked(
                        "discard-error",
                        div().relative().typed(Type::Body).text_color(t.bad_ink),
                    )
                    .child(e.message)
                }))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "discard-cancel",
                            button("discard-cancel", "Cancel", Variant::Subtle, cx)
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .on_click(move |_, window, cx| {
                                    if !busy {
                                        window.close_dialog(cx)
                                    }
                                }),
                        ))
                        .child(tracked(
                            "discard-confirm",
                            button("discard-confirm", "Discard", Variant::Danger, cx)
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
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
                            .commit_files
                            .get(&c.sha)
                            .filter(|_| self.expanded.contains(&c.sha))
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
            "ship": self.ship_gate(cx).map(|g| json!({
                "livePr": g.live_pr,
                "ready": g.ready,
                "blocked": g.blocked,
                "shipping": g.shipping,
            })),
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
                .tabular()
                .text_color(if n > 0 { on } else { t.ink_dim.opacity(0.6) })
                .child(format!("{sign}{n}"))
        };
        let branch_row = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(8.0))
            .py(zpx(4.0))
            .rounded(zpx(6.0))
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
        let ship = self
            .ship_gate(cx)
            .filter(|g| g.ready || g.blocked.is_some())
            .map(|gate| {
                let off = !gate.ready || gate.shipping;
                tracked(
                    "changes-ship",
                    git_button("changes-ship", Key::PullRequest, "Ship", true, &t)
                        .when(off, |b| b.opacity(0.6))
                        .when(!off, |b| {
                            b.on_click(
                                cx.listener(|this, _, window, cx| this.ship_check(window, cx)),
                            )
                        }),
                )
            });
        let commit = (changed > 0).then(|| {
            let busy = committing(&self.workstream, cx).is_some();
            tracked(
                "changes-commit",
                git_button(
                    "changes-commit",
                    Key::Commit,
                    format!("Commit · {changed}"),
                    false,
                    &t,
                )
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
                        .h(zpx(36.0))
                        .px(zpx(12.0))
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
                                .gap(zpx(8.0))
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
                        .px(zpx(12.0))
                        .pb(zpx(12.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(8.0))
                        .child(branch_row)
                        .when(detached, |el| {
                            el.child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.warn_ink)
                                    .child("HEAD is detached (rebase or bisect in progress)"),
                            )
                        })
                        .when(commit.is_some() || ship.is_some(), |el| {
                            el.child(div().flex().gap(zpx(8.0)).children(commit).children(ship))
                        }),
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
                    .px(zpx(8.0))
                    .py(zpx(4.0))
                    .rounded(zpx(6.0))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |el| el.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(pane, cx)))
                    .child(label),
            )
        });
        div()
            .h(zpx(36.0))
            .flex_none()
            .px(zpx(12.0))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(t.edge)
            .child(div().flex().items_center().gap(zpx(4.0)).children(tabs))
            .when(self.pane == Pane::Changes, |el| {
                el.child(
                    div()
                        .px(zpx(6.0))
                        .rounded(zpx(3.0))
                        .bg(t.panel_2)
                        .typed(Type::Ui)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink_dim)
                        .child(self.changed(cx).to_string()),
                )
            })
    }

    fn card(title: &'static str, body: impl IntoElement, t: &Tokens) -> AnyElement {
        div()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(zpx(12.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(title),
            )
            .child(
                div()
                    .mt(zpx(4.0))
                    .typed(Type::Ui)
                    .line_height(Type::Ui.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(body),
            )
            .into_any_element()
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let docs: Vec<(String, &'static str)> = self
            .docs
            .as_ref()
            .and_then(|q| q.read(cx).last().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|d| doc_kind(&d.doc_path).map(|k| (d.doc_path, k)))
            .collect();
        let docs = (!docs.is_empty()).then(|| self.docs_card(docs, cx));
        let status = self.status.as_ref().map(|q| {
            let q = q.read(cx);
            (q.last().cloned(), q.error().map(|e| e.message.clone()))
        });
        let body = match status {
            None => Vec::new(),
            Some((None, Some(message))) => vec![div()
                .typed(Type::Body)
                .text_color(t.bad_ink)
                .child(message)
                .into_any_element()],
            Some((None, None)) => vec![div()
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child("Loading…")
                .into_any_element()],
            Some((Some(status), _)) if status.staged.is_empty() && status.unstaged.is_empty() => {
                vec![Self::card(
                    "No changes yet",
                    "Edits in this workstream's worktree show up here.",
                    &t,
                )]
            }
            Some((Some(status), _)) => vec![
                self.section(false, &status.unstaged, cx),
                self.section(true, &status.staged, cx),
            ],
        };
        docs.into_iter().chain(body).collect()
    }

    fn docs_card(&self, docs: Vec<(String, &'static str)>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rows: Vec<AnyElement> = docs
            .into_iter()
            .map(|(path, kind)| {
                let id = format!("changes-doc:{path}");
                let spec = TabSpec::keyed(DOC, path.clone(), doc_title(&path));
                tracked(
                    id.clone(),
                    row(SharedString::from(id), Tier::Compact, cx)
                        .gap(zpx(8.0))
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
                                .px(zpx(6.0))
                                .rounded(zpx(3.0))
                                .bg(t.panel)
                                .typed(Type::UiSm)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink_dim)
                                .child(kind),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx)),
                        ),
                )
                .into_any_element()
            })
            .collect();
        div()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(zpx(8.0))
            .child(
                div()
                    .px(zpx(4.0))
                    .pb(zpx(6.0))
                    .typed(Type::Ui)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child("Documents"),
            )
            .children(rows)
            .into_any_element()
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
            .mb(zpx(4.0))
            .px(zpx(4.0))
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
                        .px(zpx(6.0))
                        .py(zpx(2.0))
                        .rounded(zpx(4.0))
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
                .px(zpx(4.0))
                .pb(zpx(4.0))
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
                    .size(zpx(20.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.0))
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
            .gap(zpx(8.0))
            .pl(indent(0, 6.))
            .pr(zpx(4.0))
            .child(
                div()
                    .w(zpx(12.0))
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
                menu.item(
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
                )
                .when(!staged, |menu| {
                    menu.item(item("change-menu:discard", "Discard changes…").on_click(
                        move |_, window, cx| {
                            p3.update(cx, |p, cx| p.confirm_discard(path2.clone(), window, cx))
                        },
                    ))
                })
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
                Some(e) => div()
                    .typed(Type::Body)
                    .text_color(t.bad_ink)
                    .child(e.message.clone()),
                None => div().typed(Type::Ui).text_color(t.ink_4).child("Loading…"),
            };
            return vec![note.into_any_element()];
        };
        let (base, ahead) = self
            .view(cx)
            .map(|v| (v.item.base_branch, v.git.base.ahead as usize))
            .unzip();
        if commits.is_empty() {
            let base = base.unwrap_or_else(|| "its base branch".into());
            return vec![Self::card(
                "No commits yet",
                mono(
                    "Commits this workstream adds on top of ",
                    &base,
                    " show up here.",
                ),
                &t,
            )];
        }
        let more = ahead
            .filter(|&total| commits.len() == LISTED_COMMITS && total > LISTED_COMMITS)
            .map(|total| {
                let base = base.unwrap_or_else(|| "<base>".into());
                div()
                    .px(zpx(6.0))
                    .py(zpx(8.0))
                    .typed(Type::Ui)
                    .line_height(Type::Ui.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(mono(
                        &format!("Showing the newest {LISTED_COMMITS} of {total} commits. "),
                        &format!("git log {base}..HEAD"),
                        " lists the rest.",
                    ))
                    .into_any_element()
            });
        commits
            .iter()
            .map(|c| self.commit_row(c, cx))
            .chain(more)
            .collect()
    }

    fn commit_row(&self, commit: &CommitEntry, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.expanded.contains(&commit.sha);
        let id = format!("commit:{}", commit.sha);
        let sha = commit.sha.clone();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(8.0))
                .pl(zpx(6.0))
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
            .pl(zpx(26.0))
            .pb(zpx(4.0))
            .flex()
            .gap(zpx(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(commit.author.clone())
            .child("·")
            .child(relative_time(commit.time_ms));
        let files: Vec<AnyElement> = if open {
            let query = self.commit_files.get(&commit.sha).map(|q| q.read(cx));
            match query.and_then(|q| q.last().cloned()) {
                Some(files) if files.is_empty() => vec![div()
                    .pl(zpx(26.0))
                    .pb(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("No files changed.")
                    .into_any_element()],
                Some(files) => files
                    .iter()
                    .map(|f| self.commit_file(&commit.sha, f, cx))
                    .collect(),
                None => vec![div()
                    .pl(zpx(26.0))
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
                .gap(zpx(8.0))
                .pl(zpx(26.0))
                .child(
                    div()
                        .w(zpx(12.0))
                        .flex_none()
                        .text_center()
                        .typed(Type::Meta)
                        .font_weight(FontWeight::SEMIBOLD)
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

    fn render_dir(&self, path: &str, depth: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(query) = self.dirs.get(path) else {
            return Vec::new();
        };
        let query = query.read(cx);
        let Some(entries) = query.last().cloned() else {
            let note = div().pl(indent(depth, 8.)).py(zpx(4.0));
            let note = match query.error() {
                Some(e) => note
                    .typed(Type::Body)
                    .text_color(t.bad_ink)
                    .child(e.message.clone()),
                None => note.typed(Type::Ui).text_color(t.ink_4).child("Loading…"),
            };
            return vec![note.into_any_element()];
        };
        entries
            .into_iter()
            .flat_map(|entry| self.dir_entry(entry, depth, cx))
            .collect()
    }

    fn dir_entry(&self, entry: DirEntry, depth: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        if !entry.is_dir {
            let id = format!("files-file:{}", entry.path);
            let spec = TabSpec::keyed(FILE, entry.path.clone(), entry.name.clone());
            return vec![tracked(
                id.clone(),
                row(SharedString::from(id), Tier::Compact, cx)
                    .gap(zpx(8.0))
                    .pl(indent(depth + 1, 8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(entry.name),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx))),
            )
            .into_any_element()];
        }
        let open = self.open_dirs.contains(&entry.path);
        let id = format!("files-dir:{}", entry.path);
        let dir = entry.path.clone();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(6.0))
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
                        .child(entry.name),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.open_dir(dir.clone(), cx))),
        )
        .into_any_element();
        let contents = if open {
            self.render_dir(&entry.path, depth + 1, cx)
        } else {
            Vec::new()
        };
        std::iter::once(head).chain(contents).collect()
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.pane {
            Pane::Changes => self.render_changes(cx),
            Pane::Commits => vec![div().children(self.render_commits(cx)).into_any_element()],
            Pane::Files => vec![div()
                .children(self.render_dir("", 0, cx))
                .into_any_element()],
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
                    .p(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .children(body),
            )
    }
}
