//! The workstream page's changes sidebar (`GitPanel`, `ChangesPanel`, `CommitsPanel`): a git
//! header with the PR card, Commit and Ship, then Changes, Commits, Files and Memory. Stage, unstage
//! and discard run only on a click, and discard asks first. A folder workstream shows Files and Memory.

mod actions;
mod aside;
mod changes_pane;
mod checks;
mod commit;
mod commits_pane;
mod files_pane;
mod header;
mod kept;
mod merge;
pub(crate) mod ship;
mod ui;

pub use aside::{
    PlanAsideKey, aside, checks, dump, follow_plan, panel, plan_available, resize, shows, toggle,
    warm,
};

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Weak;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, Global, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, ParentElement as _, Render, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::{CommitEntry, DirEntry, GitFileEntry, WorktreeGitStatus};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::{PrLookup, PrStatus};
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::workstreams::{ProjectMemory, WorkstreamBases};
use hyprlayer_core::worktree::PullOutcome;
use hyprlayer_models::{MergeEntry, MergeLine, Session, WorkstreamDoc};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use self::aside::shown;
use self::changes_pane::{CachedTrees, ChangeRow};
use self::commits_pane::CommitRow;
pub use self::kept::{KeptReads, Reads};
use self::ui::{entry_key, spanned, spinner, tip};
use crate::connection::Notice;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::files::diff::DiffKey;
use crate::navigation::{Navigation, ShellServices};
use crate::query::{Fetch, Query, fetch};
use crate::settings_store::Settings;
use crate::tabs::tree::TabSpec;

/// `list_workstream_commits` stops here.
const LISTED_COMMITS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Changes,
    Commits,
    Files,
    /// Reached from the lightbulb, not a tab.
    Memory,
}

impl Pane {
    fn name(self) -> &'static str {
        match self {
            Self::Changes => "changes",
            Self::Commits => "commits",
            Self::Files => "files",
            Self::Memory => "memory",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Changes => "Changes",
            Self::Commits => "Commits",
            Self::Files => "Files",
            Self::Memory => "Memory",
        }
    }
}

/// `ChangeSection`'s `view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    List,
    Tree,
}

impl Layout {
    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Tree => "tree",
        }
    }
}

/// A `GitPanel` mutation: running, or how it last ended until dismissed or run again.
#[derive(Clone, Debug)]
enum Call<T> {
    Idle,
    Running,
    Done(T),
    Failed(UiError),
}

impl<T> Call<T> {
    fn running(&self) -> bool {
        matches!(self, Self::Running)
    }

    fn done(&self) -> Option<&T> {
        match self {
            Self::Done(value) => Some(value),
            _ => None,
        }
    }

    fn failed(&self) -> Option<&UiError> {
        match self {
            Self::Failed(e) => Some(e),
            _ => None,
        }
    }
}

struct Calls {
    fetch: Call<()>,
    /// The target-branch menu's own fetch, whose failure it ignores.
    refetch_bases: Call<()>,
    set_base: Call<()>,
    pull_branch: Call<PullOutcome>,
    update: Call<PullOutcome>,
    merge: Call<()>,
}

type Slot<T> = fn(&mut Calls) -> &mut Call<T>;

/// How long a PR hand-off waits for the Ship tab's session to load.
const SEND_TICK: Duration = Duration::from_millis(200);
const SEND_TICKS: u32 = 75;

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

type WatchRequest = (Arc<RpcClient>, String, oneshot::Sender<()>);

#[derive(Default)]
struct Asked {
    next: Option<WatchRequest>,
    running: bool,
}

impl Global for Watch {}

impl Watch {
    fn take(&self) -> Option<WatchRequest> {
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
    services: ShellServices,
    pub workstream: String,
    folder: bool,
    pane: Pane,
    status: Option<Read<String, WorktreeGitStatus>>,
    docs: Option<Read<String, Vec<WorkstreamDoc>>>,
    commits: Option<Read<String, Vec<CommitEntry>>>,
    memory: Option<Read<String, ProjectMemory>>,
    /// Read while the target-branch menu is open, keyed by project.
    bases: Option<Read<String, WorkstreamBases>>,
    base_menu: bool,
    merge_menu: bool,
    settings: Entity<Settings>,
    calls: Calls,
    layout: Layout,
    /// `ChangeSection`'s collapsed folders, by side (staged) and path.
    collapsed: BTreeSet<(bool, String)>,
    /// The Refresh button's pane and the read count its spinner waits past.
    refreshing: Option<(Pane, u64)>,
    /// Read on first expand and kept.
    commit_files: BTreeMap<String, Read<(String, String), Vec<GitFileEntry>>>,
    expanded: BTreeSet<String>,
    dirs: BTreeMap<String, Read<(String, String), Vec<DirEntry>>>,
    open_dirs: BTreeSet<String>,
    /// Incremented on each `refresh()`, so closed dirs are skipped and re-validated only if reopened.
    dir_gen: u64,
    dir_seen_gen: BTreeMap<String, u64>,
    /// Incremented whenever `status` notifies; keys `cached_trees`.
    status_rev: u64,
    cached_trees: Option<CachedTrees>,
    /// Last emitted Ship gate, so `GateMoved` fires only on an actual gate transition.
    last_gate: Option<ship::Gate>,
    changes_list: ListState,
    changes_items: Vec<ChangeRow>,
    changes_keys: Vec<String>,
    commits_list: ListState,
    commits_items: Vec<CommitRow>,
    commits_keys: Vec<String>,
    discarding: bool,
    discard_error: Option<UiError>,
    workstreams: Read<(), Vec<WorkstreamView>>,
    sessions: Read<(), Vec<ActiveSession>>,
    pr: Option<Read<String, PrLookup>>,
    /// Read when the ship check opens, as `useReview` is.
    review: Option<Read<String, ReviewView>>,
    checking: Weak<Cell<bool>>,
    /// Every session, ended ones too, which name the implement agent in the check.
    history: Option<Read<String, Vec<Session>>>,
    /// Mounted under every aside view, so it lives apart from this panel's column.
    pub checks: Entity<checks::Checks>,
    _subscriptions: Vec<Subscription>,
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
    let nav = cx.try_global::<ShellServices>()?.nav.upgrade()?;
    let panel = nav.read(cx).changes.clone()?;
    let gate = panel
        .read(cx)
        .ship_gate(cx)
        .filter(|_| panel.read(cx).workstream == workstream)?;
    Some((panel, gate))
}

/// Touched each time a changes panel notifies, so the gate's readers redraw without reading
/// Navigation, which may be mid-update when they subscribe.
#[derive(Default)]
struct GateMoved;

impl Global for GateMoved {}

/// Re-renders `cx`'s view as the Ship gate moves.
pub fn observe_ship<V: 'static>(cx: &mut Context<V>) -> Subscription {
    cx.observe_global::<GateMoved>(|_, cx| cx.notify())
}

/// `ws.commit` from the shell.
pub fn commit(nav: &mut Navigation, window: &mut Window, cx: &mut Context<Navigation>) {
    let Some(panel) = shown(nav, cx) else {
        return;
    };
    let reuse = commit::live_session(nav, &panel.read(cx).workstream, cx);
    // A failed start toasts through Navigation, which this action is updating.
    window.defer(cx, move |_, cx| {
        panel.update(cx, |p, cx| p.commit(reuse, cx))
    });
}

/// One read the panel re-renders on; its own notices decide when it is stale.
fn read<K: Clone + Send + 'static, T: Send + 'static>(
    services: &ShellServices,
    key: K,
    fetch: Fetch<K, T>,
    subscriptions: &mut Vec<Subscription>,
    cx: &mut Context<ChangesPanel>,
) -> Read<K, T> {
    read_on(services, key, &[], fetch, subscriptions, cx)
}

/// `read`, re-read on `topics`.
fn read_on<K: Clone + Send + 'static, T: Send + 'static>(
    services: &ShellServices,
    key: K,
    topics: &'static [Topic],
    fetch: Fetch<K, T>,
    subscriptions: &mut Vec<Subscription>,
    cx: &mut Context<ChangesPanel>,
) -> Read<K, T> {
    let (connection, io) = (services.connection.clone(), services.io.clone());
    let query = cx.new(|cx| Query::new(key, topics, fetch, connection, io, cx));
    subscriptions.push(cx.observe(&query, |_, _, cx| cx.notify()));
    query
}

impl ChangesPanel {
    fn new(
        services: ShellServices,
        workstream: String,
        folder: bool,
        workstreams: Read<(), Vec<WorkstreamView>>,
        sessions: Read<(), Vec<ActiveSession>>,
        settings: Entity<Settings>,
        cx: &mut Context<Self>,
    ) -> Self {
        release_commits(&sessions, cx);
        let mut subscriptions = vec![
            cx.observe(&settings, |_, _, cx| cx.notify()),
            cx.observe(&workstreams, |_, _, cx| cx.notify()),
            cx.subscribe(&services.connection, Self::on_notice),
            cx.observe(&sessions, |_, q, cx| release_commits(&q, cx)),
            cx.observe_global::<Commits>(|_, cx| cx.notify()),
            cx.observe_global::<ship::Shipping>(|_, cx| cx.notify()),
            cx.observe_self(|this, cx| {
                let gate = this.ship_gate(cx);
                if gate != this.last_gate {
                    this.last_gate = gate;
                    cx.default_global::<GateMoved>();
                }
            }),
        ];
        if let Some(s) = cx.try_global::<crate::services::Services>().cloned() {
            subscriptions.push(cx.observe(&s.merge_lines, |_, _, cx| cx.notify()));
        }
        let pr = (!folder).then(|| {
            let lookup =
                fetch(
                    |c: Arc<RpcClient>, ws: String| async move { c.workstream_pr_status(ws).await },
                );
            let (connection, io) = (services.connection.clone(), services.io.clone());
            let query =
                cx.new(|cx| Query::new(workstream.clone(), &[], lookup, connection, io, cx));
            subscriptions.push(cx.observe(&query, |this, _, cx| {
                this.checks.update(cx, |_, cx| cx.notify());
                cx.notify();
            }));
            query
        });
        // `useWorkstreamSessions`: the gate's newest implement session may have ended.
        let history = (!folder).then(|| {
            let query = cx
                .try_global::<crate::services::Services>()
                .cloned()
                .map(|s| s.workstream_sessions(&workstream, cx))
                .unwrap_or_else(|| {
                    let list = fetch(|c: Arc<RpcClient>, ws: String| async move {
                        c.list_sessions(ws).await
                    });
                    let (connection, io) = (services.connection.clone(), services.io.clone());
                    let scope_ws = workstream.clone();
                    cx.new(|cx| {
                        Query::new(
                            workstream.clone(),
                            &[Topic::Sessions, Topic::ActiveSessions],
                            list,
                            connection,
                            io,
                            cx,
                        )
                        .with_scope(crate::events::for_workstream(scope_ws))
                    })
                });
            subscriptions.push(cx.observe(&query, |_, _, cx| cx.notify()));
            query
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
                let (connection, io) = (services.connection.clone(), services.io.clone());
                let status_q =
                    cx.new(|cx| Query::new(workstream.clone(), &[], status, connection, io, cx));
                subscriptions.push(cx.observe(&status_q, |this, _, cx| {
                    this.status_rev += 1;
                    cx.notify();
                }));
                (
                    Some(status_q),
                    Some(read(
                        &services,
                        workstream.clone(),
                        docs,
                        &mut subscriptions,
                        cx,
                    )),
                )
            };
        let checks = {
            let panel = cx.weak_entity();
            cx.new(|_| checks::Checks::new(panel))
        };
        let mut this = Self {
            services,
            workstream,
            folder,
            pane: if folder { Pane::Files } else { Pane::Changes },
            status,
            docs,
            commits: None,
            memory: None,
            bases: None,
            base_menu: false,
            merge_menu: false,
            settings,
            calls: Calls {
                fetch: Call::Idle,
                refetch_bases: Call::Idle,
                set_base: Call::Idle,
                pull_branch: Call::Idle,
                update: Call::Idle,
                merge: Call::Idle,
            },
            layout: Layout::List,
            collapsed: BTreeSet::new(),
            refreshing: None,
            commit_files: BTreeMap::new(),
            expanded: BTreeSet::new(),
            dirs: BTreeMap::new(),
            open_dirs: BTreeSet::new(),
            dir_gen: 0,
            dir_seen_gen: BTreeMap::new(),
            status_rev: 1,
            cached_trees: None,
            last_gate: None,
            changes_list: ListState::new(0, ListAlignment::Top, gpui::px(200.0)),
            changes_items: Vec::new(),
            changes_keys: Vec::new(),
            commits_list: ListState::new(0, ListAlignment::Top, gpui::px(200.0)),
            commits_items: Vec::new(),
            commits_keys: Vec::new(),
            discarding: false,
            discard_error: None,
            workstreams,
            sessions,
            pr,
            review: None,
            checking: Default::default(),
            history,
            checks,
            _subscriptions: subscriptions,
        };
        this.last_gate = this.ship_gate(cx);
        this.watch(cx);
        // Only the shown workstream is watched, so its sidebar row may predate a commit made while
        // it was away: read the list with this panel's first status, or the two disagree.
        this.workstreams.update(cx, |q, cx| q.invalidate(cx));
        if folder {
            this.open_dir(String::new(), cx);
        }
        this
    }

    fn opened_on(mut self, last: Reads, cx: &mut Context<Self>) -> Self {
        if let Some(pr) = &self.pr {
            pr.update(cx, |q, _| q.seed(last.pr));
        }
        if let Some(status) = &self.status {
            status.update(cx, |q, _| q.seed(last.status));
        }
        if let Some(docs) = &self.docs {
            docs.update(cx, |q, _| q.seed(last.docs));
        }
        self.last_gate = self.ship_gate(cx);
        self
    }

    pub(super) fn reads(&self, cx: &App) -> Reads {
        Reads {
            pr: (self.pr.as_ref().map(|q| q.read(cx)))
                .filter(|q| q.settled())
                .and_then(|q| q.last().cloned()),
            status: self.git_status(cx).cloned(),
            docs: (self.docs.as_ref()).and_then(|q| q.read(cx).last().cloned()),
        }
    }

    fn lookup<'a>(&'a self, cx: &'a App) -> Option<&'a PrLookup> {
        self.pr.as_ref()?.read(cx).last()
    }

    /// `knownPr`: the PR, or the last one read before a failed lookup.
    fn known(&self, cx: &App) -> Option<PrStatus> {
        self.lookup(cx).and_then(PrLookup::known).cloned()
    }

    /// The server keeps one watch per connection, and a new connection starts with none.
    fn watch(&self, cx: &mut Context<Self>) {
        let Some(client) = self.services.connection.read(cx).client() else {
            return;
        };
        let watch = cx.default_global::<Watch>().clone();
        let (done, watched) = oneshot::channel();
        let start = {
            let mut asked = watch.0.lock().unwrap_or_else(PoisonError::into_inner);
            asked.next = Some((client, self.workstream.clone(), done));
            !std::mem::replace(&mut asked.running, true)
        };
        if start {
            self.services.io.handle().spawn(async move {
                while let Some((client, ws, done)) = watch.take() {
                    match client.watch_worktree(Some(ws)).await {
                        Ok(()) => {
                            let _ = done.send(());
                        }
                        Err(e) => log::warn!("watch_worktree: {}: {}", e.code, e.message),
                    }
                }
            });
        }
        cx.spawn(async move |this, cx| {
            if watched.await.is_ok() {
                let _ = this.update(cx, |this, cx| this.reread_git(false, cx));
            }
        })
        .detach();
    }

    fn on_notice(
        &mut self,
        _: Entity<crate::connection::Connection>,
        notice: &Notice,
        cx: &mut Context<Self>,
    ) {
        match notice {
            Notice::Connected => self.watch(cx),
            Notice::Lost => {
                self.merge_menu = false;
                cx.notify();
            }
            Notice::Runtime(event) => self.on_event(event, cx),
            _ => {}
        }
    }

    fn on_event(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::WorktreeChanged { workstream_id }
                if *workstream_id == self.workstream =>
            {
                self.reread_git(false, cx);
                if let Some(q) = (self.review.as_ref()).filter(|_| self.checking.strong_count() > 0)
                {
                    q.update(cx, |q, cx| q.invalidate(cx));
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
        self.dir_gen += 1;
        let open: Vec<String> = self.open_dirs.iter().cloned().collect();
        for path in open {
            if let Some(q) = self.dirs.get(&path) {
                q.update(cx, |q, cx| q.invalidate(cx));
                self.dir_seen_gen.insert(path, self.dir_gen);
            }
        }
    }

    /// `invalidateWorktreeGit`, the lists' ahead, behind and dirty counts included, and the PR
    /// lookup when `pr`.
    fn reread_git(&mut self, pr: bool, cx: &mut Context<Self>) {
        self.refresh(cx);
        self.workstreams.update(cx, |q, cx| q.invalidate(cx));
        if let Some(q) = self.pr.as_ref().filter(|_| pr) {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    pub(super) fn view(&self, cx: &App) -> Option<WorkstreamView> {
        self.workstreams
            .read(cx)
            .last()
            .and_then(|list| list.iter().find(|w| w.item.id == self.workstream).cloned())
    }

    pub(super) fn merge_line_enabled(&self, cx: &App) -> bool {
        !self.folder
            && cx
                .try_global::<crate::services::Services>()
                .is_some_and(|s| s.merge_lines.read(cx).enabled(cx))
    }

    pub(super) fn merge_line_entry(&self, cx: &App) -> Option<(MergeLine, MergeEntry)> {
        if !self.merge_line_enabled(cx) {
            return None;
        }
        let view = self.view(cx)?;
        let services = cx.try_global::<crate::services::Services>()?;
        let ml = services.merge_lines.read(cx);
        let m = ml.entry_for(&view.item.project_path, &self.workstream, cx)?;
        m.in_line.then(|| (m.line.clone(), m.entry.clone()))
    }

    fn git_status<'a>(&'a self, cx: &'a App) -> Option<&'a WorktreeGitStatus> {
        self.status.as_ref()?.read(cx).last()
    }

    fn commits_slice<'a>(&'a self, cx: &'a App) -> Option<&'a [CommitEntry]> {
        self.commits.as_ref()?.read(cx).last().map(Vec::as_slice)
    }

    fn changed(&self, cx: &App) -> usize {
        match self.git_status(cx) {
            Some(s) => s.staged.len() + s.unstaged.len(),
            None => self.listed_changes(cx).unwrap_or_default(),
        }
    }

    fn listed_changes(&self, cx: &App) -> Option<usize> {
        (self.view(cx))
            .filter(|w| !self.folder && w.git.exists && w.git.unreadable.is_none())
            .map(|w| (w.git.dirty + w.git.untracked) as usize)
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
        let was = std::mem::replace(&mut self.pane, pane);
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
            Pane::Memory if was != Pane::Memory => match &self.memory {
                Some(q) => q.update(cx, |q, cx| q.invalidate(cx)),
                None => {
                    let list = fetch(|c: Arc<RpcClient>, ws: String| async move {
                        c.list_project_memory(ws).await
                    });
                    let ws = self.workstream.clone();
                    self.memory =
                        Some(read(&self.services, ws, list, &mut self._subscriptions, cx));
                }
            },
            _ => {}
        }
        cx.notify();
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
            "checks": self.checks.read(cx).dump(self.known(cx).as_ref()),
            "pr": self
                .pr
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .and_then(PrLookup::known)
                .map(|pr| {
                    let rules = self.merge_rules(pr, cx);
                    let in_line = self
                        .merge_line_entry(cx)
                        .map(|(l, e)| crate::state::merge_line::entry_place_pill(&l, &e));
                    json!({
                        "number": pr.number,
                        "state": pr.state,
                        "merge": {
                            "can": rules.can,
                            "queues": rules.queues,
                            "label": in_line.as_deref().unwrap_or_else(|| rules.label()),
                            "inLine": in_line,
                            "reason": rules.reason,
                        },
                        "merging": self.calls.merge.running(),
                        "error": self.calls.merge.failed().map(|e| e.message.clone()),
                    })
                }),
            "ship": self.ship_gate(cx).map(|g| json!({
                "livePr": g.live_pr,
                "ready": g.ready,
                "blocked": g.blocked,
                "shipping": g.shipping,
            })),
        })
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.pane {
            Pane::Changes => self.render_changes_list(cx),
            Pane::Commits => self.render_commits_list(cx),
            Pane::Files => div()
                .id("changes-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(div().children(self.render_dir("", 0, cx)))
                .into_any_element(),
            Pane::Memory => div()
                .id("changes-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .children(self.render_memory(cx))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(tokens(cx).ink)
            .children(self.render_header(cx))
            .child(self.render_tabs(cx))
            .child(content)
    }
}
