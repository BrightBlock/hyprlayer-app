//! The workstream page's changes sidebar (`GitPanel`, `ChangesPanel`, `CommitsPanel`): a git
//! header with the PR card, Commit and Ship, then Changes, Commits, Files and Memory. Stage, unstage
//! and discard run only on a click, and discard asks first. A folder workstream shows Files and Memory.

mod checks;
mod commit;
mod merge;
pub mod ship;

#[cfg(test)]
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::ops::Range;
#[cfg(test)]
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, list, relative, Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Div,
    Entity, FontWeight, Global, HighlightStyle, Hsla, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription,
    WeakEntity, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::claude::memory::MemoryKeyCheck;
use hyprlayer_core::gitops::{CommitEntry, DirEntry, GitFileEntry, WorktreeGitStatus};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::{
    ChecksState, MergeMethod, PrLookup, PrLookupFailure, PrState, PrStatus, ReviewDecision,
};
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::workstreams::{ProjectMemory, WorkstreamBases};
use hyprlayer_core::worktree::PullOutcome;
use hyprlayer_models::{FileChangeKind, LeadView, Session, Stage, WorkstreamDoc, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{button, icon_button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::note::{dismissible, error_note};
use hyprlayer_ui::popover::{popover, trigger};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, PROSE};
use serde_json::{json, Value};

use crate::connection::Notice;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::files::diff::{At, DiffKey};
use crate::features::files::{basename, renamed_label, rpc, short_sha, FILE};
use crate::features::library::DOC;
use crate::features::plan;
use crate::features::session::live;
use crate::features::session::tab::SessionTab;
use crate::features::session::tools::doc_title;
use crate::features::session::transcript::{harness_label, Transcript};
use crate::features::session::{ready, rows};
use crate::features::settings::store::Settings;
use crate::features::terminal::{launch_in_cli, ActionAgent};
use crate::features::workshop::chrome::menu_item;
use crate::list::changed_span;
use crate::navigation::drawer::css;
use crate::navigation::{Drawer, Navigation, Services};
use crate::query::{fetch, Fetch, Query};
use crate::state::{AsideView, AsideWidth};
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
    #[cfg(test)]
    tree_builds: Cell<usize>,
    #[cfg(test)]
    built_change_rows: Rc<Cell<usize>>,
    #[cfg(test)]
    built_commit_rows: Rc<Cell<usize>>,
    #[cfg(test)]
    test_status: Option<WorktreeGitStatus>,
    #[cfg(test)]
    test_commits: Option<Vec<CommitEntry>>,
    #[cfg(test)]
    test_gate: Option<Option<ship::Gate>>,
    discarding: bool,
    discard_error: Option<UiError>,
    workstreams: Read<(), Vec<WorkstreamView>>,
    sessions: Read<(), Vec<ActiveSession>>,
    pr: Option<Read<String, PrLookup>>,
    /// Read when the ship check opens, as `useReview` is.
    review: Option<Read<String, ReviewView>>,
    /// Every session, ended ones too, which name the implement agent in the check.
    history: Option<Read<String, Vec<Session>>>,
    /// Mounted under every aside view, so it lives apart from this panel's column.
    pub checks: Entity<checks::Checks>,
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
        let (ws, workstreams, sessions) = (
            workstream.to_string(),
            nav.workstreams.clone(),
            nav.sessions.clone(),
        );
        let settings = nav.services.settings.clone();
        nav.changes = Some(cx.new(|cx| {
            ChangesPanel::new(services, ws, folder, workstreams, sessions, settings, cx)
        }));
    }
    if !shows(nav) {
        // The Lead panel's host poll stops with the panel, except while the drawer still shows it.
        if nav.drawer != Some(Drawer::Diff) {
            nav.lead_dock.update(cx, |d, _| d.stop_host());
        }
        return None;
    }
    let t = tokens(cx);
    let width = nav.docked_aside_width();
    // A right-hand scripts dock sits between the panel and CI Checks.
    let docked = nav.scripts.read(cx).right_dock(workstream);
    let panel = panel(nav, workstream, !docked, cx)?;
    // `startDiffResize`: an 8px strip centred on the aside's outer edge, from inside its 1px border.
    let nav_entity = cx.weak_entity();
    let extent = Extent {
        size: width,
        min: AsideWidth::MIN,
        max: AsideWidth::MAX,
        grows: -1.,
    };
    let widen = move |next, _: &mut Window, cx: &mut App| {
        let _ = nav_entity.update(cx, |nav, cx| {
            nav.state.aside_width = AsideWidth::new(next);
            nav.save();
            cx.notify();
        });
    };
    let handle = splitter::keyed("changes-resize", Axis::X, extent, widen, cx)
        .absolute()
        .top_0()
        .bottom_0()
        .left(zpx(-5.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |nav, e: &MouseDownEvent, window, _| {
                nav.aside_resize_from = Some((width, css(window, e.position.x)));
            }),
        )
        .on_drag(Resize, |_, _, _, cx| cx.new(|_| gpui::Empty));
    Some(
        tracked(
            "changes",
            div()
                .relative()
                .w(zpx(width))
                .flex_none()
                .h_full()
                .border_l_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(panel)
                .child(tracked("changes-resize", handle)),
        )
        .into_any_element(),
    )
}

/// `PrChecksPanel`, last in the aside's column; under a right dock it draws the aside's left edge.
pub fn checks(nav: &Navigation, docked: bool, cx: &mut App) -> Option<Entity<checks::Checks>> {
    let checks = (nav.changes.as_ref()).map(|c| c.read(cx).checks.clone())?;
    checks.update(cx, |c, _| c.docked = docked);
    Some(checks)
}

/// The switcher row over the panel it picks: what the aside shows, and the narrow Diff drawer.
pub fn panel(
    nav: &mut Navigation,
    workstream: &str,
    with_checks: bool,
    cx: &mut Context<Navigation>,
) -> Option<gpui::Div> {
    let switcher = switcher(nav, cx);
    let picked = match aside_view(nav, cx) {
        // The Lead panel belongs to the Changes segment, so its host poll stops outside it.
        AsideView::Plan => {
            nav.lead_dock.update(cx, |d, _| d.stop_host());
            plan_panel(nav, workstream, cx)?
        }
        AsideView::Goal => {
            nav.lead_dock.update(cx, |d, _| d.stop_host());
            nav.goal.as_ref()?.aside.clone().into_any_element()
        }
        AsideView::Changes => column(nav, cx)?.into_any_element(),
    };
    let checks = with_checks.then(|| checks(nav, false, cx)).flatten();
    Some(
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(switcher)
            .child(div().flex_1().min_h_0().child(picked))
            .children(checks),
    )
}

/// The aside's column: the changes panel, or the Lead's on its own tab, then the focused tab's
/// session tasks (`SidebarTasksPanel`), which take the room they need below it.
pub fn column(nav: &mut Navigation, cx: &mut Context<Navigation>) -> Option<gpui::Div> {
    let changes = nav.changes.clone()?;
    let session = (nav.active_view())
        .and_then(|v| crate::features::session::tab::SessionTab::of(&v))
        .and_then(|tab| tab.read(cx).model().cloned());
    let tasks = session.and_then(|s| crate::features::session::tasks::tasks_panel(&s, cx));
    let panel = match lead_tab(nav, cx) {
        Some((project, _)) => {
            nav.lead_panel
                .update(cx, |p, cx| p.set_project(Some(project), cx));
            nav.lead_panel.clone().into_any_element()
        }
        // `useHostStats` stops with the panel, as the dock's own hidden state stops it.
        None => {
            nav.lead_dock.update(cx, |d, _| d.stop_host());
            changes.into_any_element()
        }
    };
    Some(
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(panel))
            .children(tasks),
    )
}

/// `leadTab`: the focused tab holds the project's Lead session, so the aside is the Lead's.
fn lead_tab(nav: &Navigation, cx: &App) -> Option<(String, LeadView)> {
    let project = nav.route.project_path()?.to_string();
    let lead = nav.lead_for(&project, cx)?;
    let session = lead.session_id.as_deref()?;
    let view = nav.active_view()?;
    (SessionTab::of(&view)?.read(cx).session_id() == Some(session)).then_some((project, lead))
}

/// What a built Plan panel is for. An inline plan's key names no file, so the session whose
/// transcript holds it is part of the panel's identity.
#[derive(PartialEq, Eq)]
pub struct PlanAsideKey {
    workstream: String,
    key: String,
    session: Option<String>,
}

/// What `usePlanAside` watches on `asideSessionId`, the focused tab's session: its own plan file,
/// its stage, whether it runs, and `hydrated` — a whole log read, so a missing plan means none.
struct PlanSignal {
    session: String,
    plan: Option<String>,
    stage: Stage,
    live: bool,
    hydrated: bool,
}

fn plan_signal(nav: &Navigation, cx: &App) -> Option<PlanSignal> {
    let view = nav.active_view()?;
    let model = SessionTab::of(&view)?.read(cx).model().cloned()?;
    let model = model.read(cx);
    let entry = model.entry()?;
    Some(PlanSignal {
        session: entry.id.clone(),
        // `usePlanKey`: the inline key too, which the panel reads from the transcript.
        plan: ready::session_plan(&entry.view.items, entry.stage).map(|plan| plan.key),
        stage: entry.stage,
        live: entry.live,
        hydrated: !entry.view.items.is_empty() && !entry.reloading,
    })
}

/// Tauri's `asideSessionId`: the focused tab's session, whose plan the aside follows.
fn plan_path(nav: &Navigation, cx: &App) -> Option<String> {
    plan_signal(nav, cx)?.plan
}

/// `usePlanAside`: the aside opens on the focused session's plan, once per session per run.
/// The implement stage's plan opens whatever the aside shows; a plan the session writes while it
/// runs opens only over a Plan panel, a hidden aside, or a Changes the person never picked.
pub fn follow_plan(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    let Some(signal) = plan_signal(nav, cx) else {
        return;
    };
    if signal.stage == Stage::Implement {
        if signal.plan.is_some() && nav.plan_auto_opened.insert(signal.session) {
            open_plan(nav, cx);
        }
        return;
    }
    if signal.plan.is_none() {
        // A restoring session is empty until its whole log lands, plan included; not a creation.
        if signal.hydrated {
            nav.plan_seen_without.insert(signal.session);
        }
        return;
    }
    if !signal.live || !nav.plan_seen_without.contains(&signal.session) {
        return;
    }
    if !nav.plan_auto_opened.insert(signal.session) {
        return;
    }
    let hidden = match nav.narrow() {
        true => nav.drawer != Some(Drawer::Diff),
        false => nav.state.changes_hidden,
    };
    let idle = nav.state.aside_view == AsideView::Changes && !nav.aside_view_chosen;
    if shows_plan(nav) || hidden || idle {
        open_plan(nav, cx);
    }
}

/// `asideShowsPlan`: the Plan panel is the one on screen.
fn shows_plan(nav: &Navigation) -> bool {
    nav.state.aside_view == AsideView::Plan
        && match nav.narrow() {
            true => nav.drawer == Some(Drawer::Diff),
            false => !nav.state.changes_hidden,
        }
}

/// `openPlanPreview`'s reveal: the Plan panel, and the aside or drawer that holds it.
fn open_plan(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    nav.state.aside_view = AsideView::Plan;
    match nav.narrow() {
        true => nav.set_drawer(Some(Drawer::Diff)),
        false => nav.state.changes_hidden = false,
    }
    nav.save();
    cx.notify();
}

/// The aside's Plan segment shows: the focused session has a plan file.
pub fn plan_available(nav: &Navigation, cx: &App) -> bool {
    plan_path(nav, cx).is_some()
}

/// The aside's Goal segment shows: the focused session has a goal, live or ended.
fn goal_available(nav: &Navigation, cx: &App) -> bool {
    (nav.goal.as_ref()).is_some_and(|w| w.source.read(cx).goal(cx).is_some())
}

/// `resolveAsideView`: the picked view while it is available, else Plan, else Goal, else Changes.
pub fn aside_view(nav: &Navigation, cx: &App) -> AsideView {
    let (plan, goal) = (plan_available(nav, cx), goal_available(nav, cx));
    match nav.state.aside_view {
        AsideView::Changes => AsideView::Changes,
        AsideView::Plan if plan => AsideView::Plan,
        AsideView::Goal if goal => AsideView::Goal,
        _ if plan => AsideView::Plan,
        _ if goal => AsideView::Goal,
        _ => AsideView::Changes,
    }
}

/// The aside's slice of the drive bridge's `state`.
pub fn dump(nav: &Navigation, cx: &App) -> Value {
    let view = aside_view(nav, cx);
    json!({
        "hidden": nav.state.changes_hidden,
        "width": nav.state.aside_width.get(),
        "view": view.as_str(),
        "segments": segments(nav, cx).iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        "changesLabel": changes_label(nav, cx),
        "plan": (nav.plan_aside.as_ref())
            .filter(|_| view == AsideView::Plan)
            .map(|(_, panel)| panel.read(cx).dump(cx)),
        "goal": (view == AsideView::Goal)
            .then(|| nav.goal.as_ref().map(|w| w.aside.read(cx).dump(cx)))
            .flatten(),
    })
}

/// The third segment reads Lead on the Lead's own tab, where it shows the Lead's panel.
fn changes_label(nav: &Navigation, cx: &App) -> &'static str {
    match lead_tab(nav, cx) {
        Some(_) => "Lead",
        None => "Changes",
    }
}

/// The segments the switcher offers: none until Plan or Goal has something to show.
pub fn segments(nav: &Navigation, cx: &App) -> Vec<AsideView> {
    let (plan, goal) = (plan_available(nav, cx), goal_available(nav, cx));
    match plan || goal {
        true => [
            plan.then_some(AsideView::Plan),
            goal.then_some(AsideView::Goal),
            Some(AsideView::Changes),
        ]
        .into_iter()
        .flatten()
        .collect(),
        false => Vec::new(),
    }
}

/// `SegmentedControl` over the aside's panels, shown only once one of Plan and Goal has
/// something to show. A lone Changes segment is no switcher, so it stays hidden.
fn switcher(nav: &Navigation, cx: &mut Context<Navigation>) -> Option<AnyElement> {
    let views = segments(nav, cx);
    if views.is_empty() {
        return None;
    }
    let (t, shown) = (tokens(cx), aside_view(nav, cx));
    let changes = changes_label(nav, cx);
    let segment = |this: AsideView, cx: &mut Context<Navigation>| {
        let (id, on) = (format!("aside-view:{}", this.as_str()), shown == this);
        let label = match this {
            AsideView::Plan => "Plan",
            AsideView::Goal => "Goal",
            AsideView::Changes => changes,
        };
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .px(zpx(10.))
                .py(zpx(2.))
                .rounded(zpx(2.))
                .cursor_pointer()
                .typed(Type::Ui)
                .font_weight(if on {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if on { t.ink } else { t.ink_2 })
                .when(on, |el| el.bg(t.panel).shadow_sm())
                .hover(move |s| s.text_color(t.ink))
                // `setAsideView` records the choice, which auto-open never overrides.
                .on_click(cx.listener(move |nav, _, _, cx| {
                    nav.state.aside_view = this;
                    nav.aside_view_chosen = true;
                    nav.save();
                    cx.notify();
                }))
                .child(label),
        )
    };
    let buttons: Vec<_> = views.into_iter().map(|v| segment(v, cx)).collect();
    Some(
        div()
            .flex()
            .flex_none()
            .h(zpx(36.))
            .items_center()
            .px(zpx(8.))
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded(zpx(3.))
                    .bg(t.panel_2)
                    .p(zpx(2.))
                    .children(buttons),
            )
            .into_any_element(),
    )
}

/// The focused session's transcript, which holds an inline plan's text and the card to jump to.
fn focused_transcript(nav: &Navigation, cx: &App) -> Option<Entity<Transcript>> {
    let view = nav.active_view()?;
    SessionTab::of(&view)?.read(cx).transcript(cx)
}

/// The Plan panel, built once per plan and kept while it stays the focused session's.
fn plan_panel(
    nav: &mut Navigation,
    workstream: &str,
    cx: &mut Context<Navigation>,
) -> Option<AnyElement> {
    let signal = plan_signal(nav, cx)?;
    let path = signal.plan?;
    let inline = (path == rows::INLINE_PLAN_KEY)
        .then(|| focused_transcript(nav, cx))
        .flatten();
    let at = PlanAsideKey {
        workstream: workstream.to_string(),
        key: path.clone(),
        session: inline.is_some().then_some(signal.session),
    };
    let project = nav.workstream(workstream, cx)?.item.project_path;
    if (nav.plan_aside.as_ref()).is_none_or(|(keyed, _)| *keyed != at) {
        let services = nav.services();
        let view = plan::aside(services, workstream, &project, &path, inline, cx);
        nav.plan_aside = Some((at, view));
    }
    (nav.plan_aside.as_ref()).map(|(_, view)| view.clone().into_any_element())
}

/// The resize handle's drag.
pub struct Resize;

/// Whether the aside shows: `!diffHidden`, and not `isNarrow`, where Tauri moves it into a drawer.
pub fn shows(nav: &Navigation) -> bool {
    !nav.state.changes_hidden && !nav.narrow()
}

/// `startEdgeDrag`: the delta from where the drag started, since the pointer sits anywhere in the
/// 8px handle and GPUI starts a drag only once it has moved.
pub fn resize(
    nav: &mut Navigation,
    event: &gpui::DragMoveEvent<Resize>,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) {
    let Some((width, from)) = nav.aside_resize_from else {
        return;
    };
    // The aside's right edge is the window's, so dragging left widens it.
    let next = AsideWidth::new(width + from - css(window, event.event.position.x));
    if next != nav.state.aside_width {
        nav.state.aside_width = next;
        cx.notify();
    }
}

/// `view.toggleChangesSidebar`, on a workstream page.
pub fn toggle(nav: &mut Navigation, window: &mut Window, cx: &mut Context<Navigation>) {
    let Some(ws) = nav.route.item().map(str::to_string) else {
        return;
    };
    if nav.narrow() {
        nav.toggle_drawer(crate::navigation::Drawer::Diff);
    } else {
        nav.state.changes_hidden = !nav.state.changes_hidden;
        if nav.state.changes_hidden {
            nav.scripts
                .update(cx, |s, cx| s.release_focus(&ws, window, cx));
        }
        nav.save();
    }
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

fn seconds_since(ms: f64) -> u64 {
    let now = chrono::Utc::now().timestamp_millis() as f64;
    ((now - ms) / 1000.).max(0.).floor() as u64
}

/// `ageToken`.
fn age_token(minutes: u64) -> String {
    let days = minutes / (60 * 24);
    match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => match days {
            0..7 => format!("{days}d"),
            7..35 => format!("{}w", days / 7),
            35..365 => format!("{}mo", days / 30),
            _ => format!("{}y", days / 365),
        },
    }
}

/// `formatRelativeTime`.
fn relative_time(ms: f64) -> String {
    match seconds_since(ms) {
        0..10 => "just now".into(),
        s @ 10..60 => format!("{s}s ago"),
        s => format!("{} ago", age_token(s / 60)),
    }
}

/// `formatCompactAge`.
fn compact_age(ms: f64) -> String {
    age_token(seconds_since(ms) / 60)
}

/// `FileTypeIcon`: a glyph and tone by extension.
fn file_type(name: &str, t: &Tokens) -> (Key, Hsla) {
    let ext = name
        .rfind('.')
        .filter(|&dot| dot > 0)
        .map(|dot| name[dot + 1..].to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ts" | "js" | "mjs" | "cjs" | "rs" | "py" | "go" | "rb" | "java" | "c" | "h" | "cpp"
        | "cc" | "cxx" | "hpp" | "cs" | "php" | "swift" | "kt" | "kts" | "sh" | "bash" | "zsh"
        | "sql" | "lua" => (Key::Code, t.brand),
        "tsx" | "jsx" | "html" | "htm" | "vue" | "svelte" | "xml" => (Key::Code, t.accent),
        "css" | "scss" | "sass" | "less" => (Key::Hash, t.brand_soft),
        "json" | "yaml" | "yml" | "toml" | "ini" | "env" | "lock" | "csv" => {
            (Key::Braces, t.warn_ink)
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif" | "svg" => {
            (Key::Image, t.ok)
        }
        _ => (Key::File, t.ink_dim),
    }
}

fn file_icon(name: &str, t: &Tokens) -> Div {
    let (key, tone) = file_type(name, t);
    div()
        .flex_none()
        .text_color(tone)
        .child(icon(key, IconSize::Xs))
}

/// `Spinner`, held still as everywhere else in this client.
fn spinner(size: IconSize, t: &Tokens) -> Div {
    div()
        .flex_none()
        .text_color(t.ink_dim)
        .child(icon(Key::Loading, size))
}

/// A pane's first read: `flex justify-center p-6`.
fn loading(t: &Tokens) -> AnyElement {
    div()
        .flex()
        .justify_center()
        .p(zpx(24.0))
        .child(spinner(IconSize::Md, t))
        .into_any_element()
}

fn note_for(e: &UiError, cx: &App) -> Div {
    error_note(e.message.clone(), e.remedy.clone(), cx)
}

/// `TailFirst`: truncates from the start, keeping a branch name's end.
fn tail_first(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_start()
        .child(text.into())
}

fn short_branch(r: &str) -> &str {
    r.strip_prefix("origin/").unwrap_or(r)
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn fast_forward_label(upstream: &str, behind: u32) -> String {
    format!(
        "Pull {upstream}, fast-forwarding {behind} commit{} in",
        plural(behind as usize)
    )
}

/// A `title` attribute.
fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// `Badge`.
fn badge(text: impl Into<SharedString>, bg: Hsla, ink: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .bg(bg)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(text.into())
}

/// `TreeLevel`'s order: folders first, then `localeCompare`, which ignores case first and puts
/// lowercase before uppercase.
type TreeKey = (bool, String, Reverse<String>);

fn tree_key(name: &str, file: bool) -> TreeKey {
    (file, name.to_lowercase(), Reverse(name.to_string()))
}

/// `buildTree`: each leaf indexes into `status.unstaged` or `status.staged` so the tree can be
/// cached across renders without cloning `GitFileEntry`.
#[derive(Default)]
struct TreeNode {
    entry: Option<usize>,
    children: BTreeMap<TreeKey, TreeNode>,
}

struct CachedTrees {
    rev: u64,
    unstaged: TreeNode,
    staged: TreeNode,
}

fn build_tree(entries: &[GitFileEntry]) -> TreeNode {
    entries
        .iter()
        .enumerate()
        .fold(TreeNode::default(), |mut root, (idx, entry)| {
            let parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty()).collect();
            if let Some((leaf, dirs)) = parts.split_last() {
                let parent = dirs.iter().fold(&mut root, |node, dir| {
                    node.children.entry(tree_key(dir, false)).or_default()
                });
                parent
                    .children
                    .entry(tree_key(leaf, true))
                    .or_default()
                    .entry = Some(idx);
            }
            root
        })
}

enum ChangeRow {
    DocsCard(Vec<(String, &'static str)>),
    Loading,
    Error(UiError),
    EmptyCard,
    LayoutToggle {
        spaced: bool,
    },
    SectionHead {
        staged: bool,
        count: usize,
        spaced: bool,
    },
    SectionEmpty,
    TreeDir {
        staged: bool,
        name: String,
        path: String,
        open: bool,
        depth: usize,
    },
    File {
        staged: bool,
        index: usize,
        depth: usize,
        leaf_only: bool,
    },
}

enum CommitRow {
    Loading,
    Error(UiError),
    EmptyCard(String),
    Commit { index: usize },
    FilesLoading,
    FilesError(UiError),
    FilesEmpty,
    CommitFile { commit_idx: usize, file_idx: usize },
    MoreFooter { total: usize, base: String },
}

/// `QuotaLow`.
fn quota_low(text: String, t: &Tokens) -> AnyElement {
    div()
        .id("changes-quota-low")
        .flex_none()
        .text_color(t.warn_ink)
        .tooltip(tip(text))
        .child(icon(Key::QuotaLow, IconSize::Sm))
        .into_any_element()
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
    read_on(services, key, &[], fetch, subscriptions, cx)
}

/// `read`, re-read on `topics`.
fn read_on<K: Clone + Send + 'static, T: Send + 'static>(
    services: &Services,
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

/// `treeIndent(depth, base)`.
fn indent(depth: usize, base: f32) -> gpui::Rems {
    zpx(base + depth as f32 * 14.)
}

fn spanned(before: &str, part: &str, after: &str) -> (String, Range<usize>) {
    let at = before.len();
    (format!("{before}{part}{after}"), at..at + part.len())
}

/// A `<span className="font-mono">` inside running text.
fn mono(before: &str, part: &str, after: &str) -> StyledText {
    let (text, at) = spanned(before, part, after);
    // An override reaches only a run inside its range, so the span gets runs of its own.
    StyledText::new(text)
        .with_highlights([(at.clone(), HighlightStyle::default())])
        .with_font_family_overrides([(at, fonts::MONO.into())])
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        services: Services,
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
            #[cfg(test)]
            tree_builds: Cell::new(0),
            #[cfg(test)]
            built_change_rows: Rc::default(),
            #[cfg(test)]
            built_commit_rows: Rc::default(),
            #[cfg(test)]
            test_status: None,
            #[cfg(test)]
            test_commits: None,
            #[cfg(test)]
            test_gate: None,
            discarding: false,
            discard_error: None,
            workstreams,
            sessions,
            pr,
            review: None,
            history,
            checks,
            _subscriptions: subscriptions,
        };
        this.last_gate = this.ship_gate(cx);
        this.watch(cx);
        if folder {
            this.open_dir(String::new(), cx);
        }
        this
    }

    /// `knownPr`: the PR, or the last one read before a failed lookup.
    fn known(&self, cx: &App) -> Option<PrStatus> {
        (self.pr.as_ref())
            .and_then(|q| q.read(cx).last())
            .and_then(PrLookup::known)
            .cloned()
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
                self.reread_git(false, cx)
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

    /// Runs one of `GitPanel`'s calls unless it is running, keeps how it ended, then `then(ok)`.
    fn mutate<T, Fut>(
        &mut self,
        slot: Slot<T>,
        call: impl FnOnce(Arc<RpcClient>, String) -> Fut,
        then: fn(&mut Self, bool, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        if slot(&mut self.calls).running() {
            return;
        }
        *slot(&mut self.calls) = Call::Running;
        cx.notify();
        let ws = self.workstream.clone();
        rpc(
            self,
            &self.services.clone(),
            move |c| call(c, ws),
            move |this, result, _, cx| {
                let ok = result.is_ok();
                *slot(&mut this.calls) = result.map_or_else(Call::Failed, Call::Done);
                then(this, ok, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn dismiss<T>(&mut self, slot: Slot<T>, cx: &mut Context<Self>) {
        *slot(&mut self.calls) = Call::Idle;
        cx.notify();
    }

    /// `useFetchWorkstreamRemote`.
    fn fetch_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.fetch,
            |c, ws| async move { c.fetch_workstream_remote(ws).await },
            |this, _, cx| this.reread_git(true, cx),
            window,
            cx,
        );
    }

    /// `refreshBranches`: fetch, then re-list the bases whatever the fetch did.
    fn refetch_bases(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.refetch_bases,
            |c, ws| async move { c.fetch_workstream_remote(ws).await },
            |this, _, cx| {
                this.reread_git(true, cx);
                if let Some(q) = &this.bases {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
            },
            window,
            cx,
        );
    }

    /// `useSetWorkstreamBase`.
    fn set_base(&mut self, base: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.set_base,
            move |c, ws| async move { c.set_workstream_base_branch(ws, base).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(true, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `usePullWorkstreamBranch`.
    fn pull_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.pull_branch,
            |c, ws| async move { c.pull_workstream_branch(ws).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(false, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `useUpdateFromBase`.
    fn update_from_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.update,
            |c, ws| async move { c.update_workstream_from_base(ws).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(false, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `useMergePr`.
    fn merge(&mut self, method: MergeMethod, window: &mut Window, cx: &mut Context<Self>) {
        self.merge_menu = false;
        self.mutate(
            |c| &mut c.merge,
            move |c, ws| async move { c.merge_workstream_pr(ws, method).await },
            // `invalidateWorkstreamPr` and `invalidateWorkstream`.
            |this, ok, cx| {
                if ok {
                    this.reread_git(true, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `addressPrFeedback`: the Ship tab's live session takes it, else a new Revise session.
    /// Tauri's one Ship tab holds the newest Ship or Revise session; here each has its own.
    fn address(&mut self, feedback: ship::Feedback, number: u32, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        let nav = self.services.nav.clone();
        let text = feedback.instruction(number);
        let live = self
            .active(cx)
            .filter(|s| matches!(s.stage, Stage::Ship | Stage::Revise) && s.archived_at.is_none())
            .max_by(|a, b| a.started_at.total_cmp(&b.started_at))
            .filter(|s| !is_terminal(s.state))
            .map(|s| s.id.clone());
        if let Some(session) = live {
            let _ = nav.update(cx, |n, cx| n.select_agent_tab(&ws, &session, "Ship", cx));
            let timeout = SEND_TICK * SEND_TICKS;
            cx.spawn(async move |_, cx| {
                if let Some(model) = live::wait_ready(&session, timeout, cx).await {
                    cx.update(|cx| {
                        model.update(cx, |m, cx| m.send_message(text, vec![], None, false, cx));
                    });
                    return;
                }
                let unread = UiError {
                    code: "dropped".into(),
                    message: "The Ship chat didn't load, so the feedback wasn't sent.".into(),
                    remedy: None,
                };
                cx.update(|cx| {
                    let _ = nav.update(cx, |n, cx| n.fail(&unread, cx));
                });
            })
            .detach();
            return;
        }
        let title = match feedback {
            ship::Feedback::Ci => "Fix CI",
            ship::Feedback::Comments => "Address comments",
        };
        let action = ActionAgent::new(Stage::Revise, title).input(text.clone());
        if launch_in_cli(&ws, action, cx).is_some() {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(&UiError::disconnected(), cx);
            return;
        };
        let sessions = self.sessions.clone();
        let started = self
            .services
            .io
            .spawn(ship::revise(client, ws.clone(), text));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            cx.update(|cx| {
                let _ = nav.update(cx, |n, cx| match started {
                    Ok(session) => n.select_agent_tab(&ws, &session, "Ship", cx),
                    Err(e) => n.fail(&e.into(), cx),
                });
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
    }

    /// `useWorkstreamBases(projectPath, open)`: read afresh on every open.
    fn base_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.base_menu = open;
        match (&self.bases, open) {
            (Some(q), true) => q.update(cx, |q, cx| q.invalidate(cx)),
            (None, true) => {
                if let Some(view) = self.view(cx) {
                    let list = fetch(|c: Arc<RpcClient>, project: String| async move {
                        c.list_workstream_bases(project).await
                    });
                    self.bases = Some(read(
                        &self.services,
                        view.item.project_path,
                        list,
                        &mut self._subscriptions,
                        cx,
                    ));
                }
            }
            (_, false) => {}
        }
        cx.notify();
    }

    fn pick_base(&mut self, base: String, window: &mut Window, cx: &mut Context<Self>) {
        self.base_menu(false, cx);
        let current = self.view(cx).map(|v| v.item.base_branch);
        if current.as_deref() != Some(base.as_str()) {
            self.set_base(base, window, cx);
        }
    }

    /// The Refresh button: re-reads the shown pane; Files has no spinner.
    fn refresh_pane(&mut self, cx: &mut Context<Self>) {
        fn again<K: Clone + Send + 'static, T: Send + 'static>(
            q: &Read<K, T>,
            cx: &mut App,
        ) -> u64 {
            let at = q.read(cx).fetches();
            q.update(cx, |q, cx| q.invalidate(cx));
            at
        }
        let at = match self.pane {
            Pane::Changes => self.status.as_ref().map(|q| again(q, cx)),
            Pane::Commits => self.commits.as_ref().map(|q| again(q, cx)),
            Pane::Memory => self.memory.as_ref().map(|q| again(q, cx)),
            Pane::Files => {
                for q in self.dirs.values() {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
                None
            }
        };
        self.refreshing = at.map(|at| (self.pane, at));
        cx.notify();
    }

    fn refreshing(&self, cx: &App) -> bool {
        fn waiting<K: Clone + Send + 'static, T: Send + 'static>(
            q: &Read<K, T>,
            at: u64,
            cx: &App,
        ) -> bool {
            let q = q.read(cx);
            !(q.settled() && q.fetches() > at)
        }
        match self.refreshing.filter(|(pane, _)| *pane == self.pane) {
            Some((Pane::Changes, at)) => self.status.as_ref().is_some_and(|q| waiting(q, at, cx)),
            Some((Pane::Commits, at)) => self.commits.as_ref().is_some_and(|q| waiting(q, at, cx)),
            Some((Pane::Memory, at)) => self.memory.as_ref().is_some_and(|q| waiting(q, at, cx)),
            _ => false,
        }
    }

    fn docs_collapsed(&self, cx: &App) -> bool {
        self.services
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).state.docs_collapsed)
    }

    fn toggle_docs(&mut self, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| {
                n.state.docs_collapsed = !n.state.docs_collapsed;
                n.save();
                cx.notify();
            });
        }
        cx.notify();
    }

    fn open_review(&mut self, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, crate::features::review::open);
        }
    }

    fn view(&self, cx: &App) -> Option<WorkstreamView> {
        self.workstreams
            .read(cx)
            .last()
            .and_then(|list| list.iter().find(|w| w.item.id == self.workstream).cloned())
    }

    fn git_status<'a>(&'a self, cx: &'a App) -> Option<&'a WorktreeGitStatus> {
        #[cfg(test)]
        if let Some(status) = &self.test_status {
            return Some(status);
        }
        self.status.as_ref()?.read(cx).last()
    }

    fn commits_slice<'a>(&'a self, cx: &'a App) -> Option<&'a [CommitEntry]> {
        #[cfg(test)]
        if let Some(commits) = &self.test_commits {
            return Some(commits.as_slice());
        }
        self.commits.as_ref()?.read(cx).last().map(Vec::as_slice)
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

    /// `useImplementWorking`: an open implement tab's turn wins over the row.
    fn implement_working(&self, cx: &App) -> bool {
        crate::features::review::flow::implement_working(
            &self.workstream,
            self.newest_implement(cx),
            None,
            cx,
        )
    }

    /// `newestImplementSession` over every session, ended ones too.
    fn newest_implement<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.history
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .and_then(|all| ship::newest(all.iter(), Stage::Implement))
            .or_else(|| self.implement(cx))
    }

    /// The check's agent label.
    fn implement_label(&self, cx: &App) -> &'static str {
        harness_label(self.newest_implement(cx).map(|s| s.harness))
    }

    /// Ship for this git workstream; `None` for a folder or before the lists load.
    pub fn ship_gate(&self, cx: &App) -> Option<ship::Gate> {
        #[cfg(test)]
        if let Some(gate) = &self.test_gate {
            return gate.clone();
        }
        let view = self.view(cx).filter(|_| !self.folder)?;
        // `useShipCheck`'s in-flight flag alone: `shipNow` focuses a working Ship session.
        Some(ship::gate(
            &view,
            self.changed(cx),
            self.pr.as_ref().and_then(|q| q.read(cx).last()),
            // An open implement tab can run before any row names its harness.
            (self.implement_working(cx)).then(|| self.newest_implement(cx).map(|s| s.harness)),
            ship::shipping(&self.workstream, cx),
        ))
    }

    /// `actionAgentDefaults(settings).harness`, as the Ship check names it.
    fn ship_harness(&self, cx: &App) -> &'static str {
        let settings = self.settings.read(cx).view();
        harness_label(settings.and_then(|s| commit::launch_opts(&s).harness))
    }

    /// `doShip`: the Ship check, when Ship is ready.
    pub fn ship_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ship_gate(cx).is_some_and(|g| g.open()) {
            return;
        }
        if let Some(history) = &self.history {
            history.update(cx, |q, cx| q.invalidate(cx));
        }
        match &self.review {
            Some(review) => review.update(cx, |q, cx| q.invalidate(cx)),
            None => {
                let get =
                    fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await });
                let ws = self.workstream.clone();
                self.review = Some(read(&self.services, ws, get, &mut self._subscriptions, cx));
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
        if self.in_cli(Stage::Ship, "Ship", cx) {
            // Ship's describe follow-up is armed only when a session starts, so an idle one ends.
            if let Some(session) = idle {
                self.services.io.handle().spawn(async move {
                    let _ = client.kill_session(session).await;
                });
            }
            return;
        }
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

    fn open_dir(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.open_dirs.remove(&path) {
            self.open_dirs.insert(path.clone());
            let gen = self.dir_gen;
            if let Some(existing) = self.dirs.get(&path) {
                if self.dir_seen_gen.get(&path).copied().unwrap_or(0) < gen {
                    existing.update(cx, |q, cx| q.invalidate(cx));
                    self.dir_seen_gen.insert(path, gen);
                }
            } else {
                let key = (self.workstream.clone(), path.clone());
                let list = fetch(
                    |c: Arc<RpcClient>, (ws, path): (String, String)| async move {
                        c.worktree_list_dir(ws, path).await
                    },
                );
                let q = read(&self.services, key, list, &mut self._subscriptions, cx);
                self.dirs.insert(path.clone(), q);
                self.dir_seen_gen.insert(path, gen);
            }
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
        if reuse.is_none() && self.in_cli(Stage::Commit, "Commit", cx) {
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

    /// `launchActionInCli`, when Settings send app actions to the default engine.
    fn in_cli(&self, stage: Stage, title: &str, cx: &mut Context<Self>) -> bool {
        launch_in_cli(&self.workstream, ActionAgent::new(stage, title), cx).is_some()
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
            "checks": self.checks.read(cx).dump(self.known(cx).as_ref()),
            "pr": self
                .pr
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .and_then(PrLookup::known)
                .map(|pr| {
                    let rules = self.merge_rules(pr, cx);
                    json!({
                        "number": pr.number,
                        "state": pr.state,
                        "merge": {
                            "can": rules.can,
                            "queues": rules.queues,
                            "label": rules.label(),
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

/// `AheadBehind`.
fn ahead_behind(ahead: u32, behind: u32, against: &str, t: &Tokens) -> Div {
    let count = |id: &'static str, n: u32, sign: &str, on: Hsla, title: String| {
        div()
            .id(id)
            .text_color(if n > 0 { on } else { t.ink_dim.opacity(0.6) })
            .tooltip(tip(title))
            .child(format!("{sign}{n}"))
    };
    tracked(
        "changes-ahead-behind",
        div()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .typed(Type::Meta)
            .tabular()
            .child(count(
                "changes-ahead",
                ahead,
                "↑",
                t.accent,
                format!("{ahead} commit(s) ahead of {against}"),
            ))
            .child(count(
                "changes-behind",
                behind,
                "↓",
                t.warn_ink,
                format!("{behind} commit(s) behind {against}"),
            )),
    )
}

fn busy_glyph(busy: bool, key: Key, size: IconSize, t: &Tokens) -> AnyElement {
    match busy {
        true => spinner(size, t).into_any_element(),
        false => icon(key, size).into_any_element(),
    }
}

/// `DOC_TONE`.
fn doc_tone(kind: &str, t: &Tokens) -> (Hsla, Hsla) {
    let tone = |c: Hsla| (c.opacity(0.1), c);
    match kind {
        "research" => tone(t.stages.research),
        "plan" => tone(t.stages.plan),
        "handoff" => tone(t.stages.handoff),
        _ => (t.panel_2, t.ink_dim),
    }
}

/// `PrUnknown`.
fn pr_unknown(lookup: &PrLookup, t: &Tokens) -> AnyElement {
    let text = |s: String| {
        div()
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(s)
            .into_any_element()
    };
    match lookup {
        PrLookup::Failed {
            cause: cause @ PrLookupFailure::RateLimited { .. },
            ..
        } => quota_low(ship::failure_text(cause), t),
        PrLookup::Failed { cause, .. } => {
            text(format!("PR status unknown: {}", ship::failure_text(cause)))
        }
        _ => text("PR status unknown".into()),
    }
}

fn pr_pill(id: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    div()
        .id(id)
        .relative()
        .flex()
        .h(zpx(28.0))
        .flex_none()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(6.0))
        .border_1()
        .px(zpx(10.0))
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM)
}

/// A tinted `PillButton`: `border-<tint>/40 bg-<tint>/10 text-<tint> hover:bg-<tint>/20`.
fn tinted(
    id: &'static str,
    label: &'static str,
    title: &'static str,
    (tint, ink): (Hsla, Hsla),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    tracked(
        id,
        pr_pill(id)
            .border_color(tint.opacity(0.4))
            .bg(tint.opacity(0.1))
            .text_color(ink)
            .cursor_pointer()
            .hover(move |s| s.bg(tint.opacity(0.2)))
            .tooltip(tip(title))
            .on_click(on_click)
            .child(label),
    )
    .into_any_element()
}

/// The target-branch menu, read from the panel on every frame it is open.
fn base_menu_content(weak: &WeakEntity<ChangesPanel>, cx: &App) -> Div {
    let t = tokens(cx);
    let Some(panel) = weak.upgrade() else {
        return div();
    };
    let p = panel.read(cx);
    let Some(view) = p.view(cx) else {
        return div();
    };
    let base_short = short_branch(&view.item.base_branch).to_string();
    let bases = p.bases.as_ref().map(|q| q.read(cx));
    let refreshing = p.calls.refetch_bases.running() || bases.is_some_and(|q| !q.settled());
    let loading = bases.is_none_or(|q| q.last().is_none() && !q.settled());
    let choices: Vec<(String, String)> = bases
        .and_then(|q| q.last())
        .map(|b| {
            b.branches
                .iter()
                .filter(|b| b.starts_with("origin/"))
                .map(|b| (b.clone(), short_branch(b).to_string()))
                .filter(|(_, label)| *label != view.item.branch)
                .collect()
        })
        .unwrap_or_default();
    let refresh = {
        let weak = weak.clone();
        tracked(
            "changes-base-refresh",
            div()
                .id("changes-base-refresh")
                .relative()
                .size(zpx(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(4.0))
                .text_color(t.ink_dim)
                .tooltip(tip("Fetch & prune, then refresh branches"))
                .child(busy_glyph(refreshing, Key::Sync, IconSize::Sm, &t))
                .when(refreshing, |b| b.opacity(0.5))
                .when(!refreshing, |b| {
                    b.cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.refetch_bases(window, cx));
                        })
                }),
        )
    };
    let list: Vec<AnyElement> = if loading {
        vec![div()
            .flex()
            .justify_center()
            .py(zpx(12.0))
            .child(spinner(IconSize::Sm, &t))
            .into_any_element()]
    } else if choices.is_empty() {
        let hint = if refreshing { "" } else { ", try refreshing" };
        vec![div()
            .px(zpx(8.0))
            .py(zpx(6.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(format!("No remote branches{hint}."))
            .into_any_element()]
    } else {
        choices
            .into_iter()
            .map(|(base, label)| {
                let current = label == base_short;
                let id = format!("changes-base:{label}");
                let weak = weak.clone();
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(zpx(8.0))
                        .rounded(zpx(4.0))
                        .px(zpx(8.0))
                        .py(zpx(6.0))
                        .typed(Type::Meta)
                        .text_color(if current { t.ink } else { t.ink_dim })
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                        .child(icon(Key::Branch, IconSize::Sm))
                        .child(div().min_w_0().flex_1().truncate().child(label))
                        .when(current, |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim.opacity(0.7))
                                    .child("current"),
                            )
                        })
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.pick_base(base.clone(), window, cx));
                        }),
                )
                .into_any_element()
            })
            .collect()
    };
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(8.0))
                .px(zpx(8.0))
                .py(zpx(4.0))
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child("TARGET BRANCH"),
                )
                .child(refresh),
        )
        .child(
            div()
                .id("changes-base-list")
                .max_h(zpx(240.0))
                .overflow_y_scroll()
                .children(list),
        )
}

impl ChangesPanel {
    fn render_header(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.folder {
            return None;
        }
        let t = tokens(cx);
        let view = self.view(cx)?;
        let base = short_branch(&view.item.base_branch).to_string();
        let changed = self.changed(cx);
        let fetching = self.calls.fetch.running();
        let ship = self
            .ship_gate(cx)
            .filter(|g| g.ready || g.blocked.is_some())
            .map(|gate| {
                let off = !gate.open();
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
        let fetch = tracked(
            "changes-fetch",
            icon_button("changes-fetch", false, fetching, cx)
                .tooltip(tip("Fetch remote. Refreshes ahead/behind and PR status"))
                .child(busy_glyph(fetching, Key::Sync, IconSize::Sm, &t))
                .when(!fetching, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| this.fetch_remote(window, cx)))
                }),
        );
        let card = self.pr_card(&view, cx);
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
                        .gap(zpx(8.0))
                        .child(div().typed(Type::Label).text_color(t.ink_dim).child("GIT"))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap(zpx(6.0))
                                .child(ahead_behind(
                                    view.git.base.ahead,
                                    view.git.base.behind,
                                    &base,
                                    &t,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .min_w_0()
                                        .max_w(zpx(160.0))
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(div().flex_none().child("vs\u{a0}"))
                                        .child(tail_first(base.clone())),
                                )
                                .child(fetch),
                        ),
                )
                .child(
                    div()
                        .px(zpx(12.0))
                        .pb(zpx(12.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(10.0))
                        .child(card)
                        .when(commit.is_some() || ship.is_some(), |el| {
                            el.child(div().flex().gap(zpx(8.0)).children(commit).children(ship))
                        }),
                )
                .into_any_element(),
        )
    }

    fn automerge(&self, cx: &App) -> bool {
        self.settings
            .read(cx)
            .view()
            .is_some_and(|s| s.git.automerge)
    }

    fn merge_rules(&self, pr: &PrStatus, cx: &App) -> merge::Merge {
        merge::merge(pr, self.automerge(cx), self.calls.merge.running())
    }

    /// `PrStatusBar`.
    fn pr_bar(
        &self,
        pr: &PrStatus,
        failure: Option<&PrLookupFailure>,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let rules = self.merge_rules(pr, cx);
        let open = pr.state == PrState::Open;
        let pending = self.calls.merge.running();
        let number = pr.number;
        let url = pr.url.clone();
        let stale = failure.map(|cause| match cause {
            PrLookupFailure::RateLimited { .. } => quota_low(ship::failure_text(cause), &t),
            cause => div()
                .id("changes-pr-stale")
                .typed(Type::UiSm)
                .text_color(t.warn_ink)
                .tooltip(tip("The last PR status GitHub returned"))
                .child(format!("Stale: {}", ship::failure_text(cause)))
                .into_any_element(),
        });
        let fix_ci = (open && pr.checks.state == ChecksState::Failing).then(|| {
            tinted(
                "changes-pr-fix-ci",
                "Fix CI",
                "Hand the failing checks to the agent to fix on this branch",
                (t.bad, t.bad),
                cx.listener(move |this, _, _, cx| this.address(ship::Feedback::Ci, number, cx)),
            )
        });
        let address =
            (open && pr.review_decision == Some(ReviewDecision::ChangesRequested)).then(|| {
                tinted(
                    "changes-pr-address",
                    "Address comments",
                    "Hand the review feedback to the agent to address on this branch",
                    (t.warn, t.warn_ink),
                    cx.listener(move |this, _, _, cx| {
                        this.address(ship::Feedback::Comments, number, cx)
                    }),
                )
            });
        let merge = open.then(|| self.merge_popover(&rules, pending, cx));
        let archive = (pr.state == PrState::Merged).then(|| {
            let (nav, ws) = (self.services.nav.clone(), self.workstream.clone());
            tinted(
                "changes-pr-archive",
                "Archive",
                "Merged. Removes this workstream's git worktree",
                (t.stages.revise, t.stages.revise),
                move |_, window, cx| {
                    let _ = nav.update(cx, |n, cx| n.archive_dialog(&ws, window, cx));
                },
            )
        });
        let reason = (open && !rules.can && !pending).then(|| {
            tracked(
                "changes-pr-merge-reason",
                div()
                    .relative()
                    .w_full()
                    .typed(Type::UiSm)
                    .line_height(Type::UiSm.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(rules.reason.clone()),
            )
        });
        let error = self.calls.merge.failed().map(|e| {
            tracked(
                "changes-pr-merge-error",
                div().relative().w_full().child(dismissible(
                    "changes-pr-merge-dismiss",
                    e.message.clone(),
                    e.remedy.clone(),
                    cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.merge, cx)),
                    cx,
                )),
            )
        });
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(zpx(6.0))
            .child(tracked(
                "changes-pr",
                pr_pill("changes-pr")
                    .border_color(t.edge)
                    .bg(t.edge.opacity(0.4))
                    .text_color(t.ink)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.7)))
                    .tooltip(tip(format!("{}\n{}", pr.title, pr.url)))
                    .on_click(move |_, _, cx| crate::effects::open_link(url.clone(), cx))
                    .child(icon(Key::PullRequest, IconSize::Sm))
                    .child(format!("PR #{}", pr.number))
                    .child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::External, IconSize::Xs)),
                    ),
            ))
            .when(pr.state == PrState::Closed, |el| {
                el.child(
                    pr_pill("changes-pr-closed")
                        .border_color(t.edge)
                        .bg(t.panel)
                        .text_color(t.ink_dim)
                        .child("Closed"),
                )
            })
            .children(stale)
            .children(fix_ci)
            .children(address)
            .children(merge)
            .children(archive)
            .children(reason)
            .children(error)
    }

    /// The Merge button and its methods menu.
    fn merge_popover(
        &self,
        rules: &merge::Merge,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let button = pr_pill("changes-pr-merge")
            .border_color(t.ship.opacity(0.5))
            .bg(t.ship.opacity(0.15))
            .text_color(t.ship)
            .tooltip(tip(rules.reason.clone()))
            .when(rules.can, |b| {
                b.cursor_pointer()
                    .hover(move |s| s.bg(t.ship.opacity(0.25)))
            })
            .when(!rules.can, |b| b.opacity(0.5))
            .children(pending.then(|| spinner(IconSize::Xs, &t)))
            .child(rules.label());
        if !rules.can {
            return tracked("changes-pr-merge", button).into_any_element();
        }
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("changes-pr-merge-menu")
            .anchor(Anchor::TopRight)
            .open(self.merge_menu)
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| {
                    this.merge_menu = *open;
                    cx.notify();
                });
            })
            .min_w(zpx(176.0))
            .p(zpx(4.0))
            .rounded(zpx(6.0))
            .border_color(t.edge)
            .bg(t.panel)
            .trigger(trigger(tracked("changes-pr-merge", button)))
            .content(move |_, _, cx| {
                div().flex().flex_col().children(merge::METHODS.iter().map(
                    |&(method, key, label)| {
                        let weak = weak.clone();
                        menu_item(
                            format!("changes-pr-merge:{key}"),
                            label,
                            false,
                            false,
                            None,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.merge(method, window, cx));
                        })
                    },
                ))
            })
            .into_any_element()
    }

    /// `GitPanel`'s "Pull Request" card.
    fn pr_card(&self, view: &WorkstreamView, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let lookup = self.pr.as_ref().and_then(|q| q.read(cx).last().cloned());
        let known = lookup.as_ref().and_then(PrLookup::known).cloned();
        let pr_base = known
            .as_ref()
            .map_or(String::new(), |pr| pr.base_ref_name.clone());
        let base_short = short_branch(&view.item.base_branch).to_string();
        let branch = view.git.branch.clone().unwrap_or(view.item.branch.clone());
        // pull_upstream is `merge --ff-only`, so it only applies with nothing local to replay.
        let fast_forward = view
            .git
            .upstream
            .clone()
            .filter(|u| u.ahead == 0 && u.behind > 0);
        let base_behind = match branch == base_short {
            true => 0,
            false => view.git.base.behind,
        };
        let pulling = match fast_forward {
            Some(_) => self.calls.pull_branch.running(),
            None => self.calls.update.running(),
        };
        let conflicts = match self.calls.update.done() {
            Some(PullOutcome::Conflicts { files }) => Some(files.len()),
            _ => None,
        };
        let failure = match &lookup {
            Some(PrLookup::Failed { cause, .. }) => Some(cause.clone()),
            _ => None,
        };
        let pr_line = match (&lookup, &known) {
            (Some(PrLookup::NoPr), _) => Some(
                div()
                    .flex()
                    .child(tracked(
                        "changes-attach-pr",
                        div()
                            .id("changes-attach-pr")
                            .relative()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click({
                                let (nav, ws) =
                                    (self.services.nav.clone(), self.workstream.clone());
                                move |_, window, cx| {
                                    let _ =
                                        nav.update(cx, |n, cx| n.attach_pr_dialog(&ws, window, cx));
                                }
                            })
                            .child("Attach an existing PR…"),
                    ))
                    .into_any_element(),
            ),
            (_, Some(pr)) => Some(self.pr_bar(pr, failure.as_ref(), cx).into_any_element()),
            (Some(PrLookup::NotGitHub), None) | (None, None) => None,
            (Some(lookup), None) => Some(pr_unknown(lookup, &t)),
        };
        let update =
            ((fast_forward.is_some() || base_behind > 0) && conflicts.is_none()).then(|| {
                let ff = fast_forward.clone();
                let title = match &ff {
                    Some(u) => fast_forward_label(&u.name, u.behind),
                    None => format!(
                        "Update from {} , pulling {base_behind} new commit{} in",
                        view.item.base_branch,
                        plural(base_behind as usize)
                    ),
                };
                tracked(
                    "changes-update",
                    div()
                        .id("changes-update")
                        .relative()
                        .flex()
                        .h(zpx(28.0))
                        .flex_none()
                        .items_center()
                        .gap(zpx(6.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(zpx(10.0))
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink_dim)
                        .tooltip(tip(title))
                        .child(busy_glyph(pulling, Key::Pull, IconSize::Sm, &t))
                        .child("Update")
                        .when(pulling, |b| b.opacity(0.6))
                        .when(!pulling, |b| {
                            b.cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                                .on_click(cx.listener(move |this, _, window, cx| match ff {
                                    Some(_) => this.pull_branch(window, cx),
                                    None => this.update_from_base(window, cx),
                                }))
                        }),
                )
            });
        let up_to_date = matches!(self.calls.update.done(), Some(PullOutcome::UpToDate));
        let update_error = self.calls.update.failed().map(|e| {
            dismissible(
                "changes-update-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.update, cx)),
                cx,
            )
        });
        let pull_error = self.calls.pull_branch.failed().map(|e| {
            dismissible(
                "changes-pull-branch-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.pull_branch, cx)),
                cx,
            )
        });
        tracked(
            "changes-pr-card",
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .rounded(zpx(8.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .p(zpx(10.0)),
        )
        .child(tracked(
            "changes-pr-heading",
            div()
                .relative()
                .min_w_0()
                .truncate()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("PULL REQUEST"),
        ))
            .child(self.branch_target(view, &pr_base, cx))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(zpx(8.0))
                    .child(div().min_w_0().flex_1().children(pr_line))
                    .children(update),
            )
            .children(conflicts.map(|n| {
                tracked(
                    "changes-conflicts",
                    div()
                        .relative()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.bad.opacity(0.4))
                        .bg(t.bad.opacity(0.1))
                        .px(zpx(8.0))
                        .py(zpx(6.0))
                        .typed(Type::UiSm)
                        .line_height(Type::UiSm.leading(PROSE))
                        .text_color(t.bad)
                        .child(format!(
                            "Merge conflicts in {n} file{} , resolve them in the Changes panel below, then commit.",
                            plural(n)
                        )),
                )
            }))
            .when(up_to_date, |el| {
                el.child(
                    div()
                        .px(zpx(4.0))
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child("Already up to date."),
                )
            })
            .children(update_error)
            .children(pull_error)
    }

    /// `BranchTargetRow`.
    fn branch_target(&self, view: &WorkstreamView, pr_base: &str, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let item = &view.item;
        let base_short = short_branch(&item.base_branch).to_string();
        let retargeted = !pr_base.is_empty() && pr_base != base_short;
        let detached = view.git.exists && view.git.branch.is_none();
        let branch = view.git.branch.clone().unwrap_or(item.branch.clone());
        let setting = self.calls.set_base.running();
        let chip_title = match (detached, branch == item.branch) {
            (true, _) => format!(
                "{} , HEAD is detached (rebase or bisect in progress)",
                item.branch
            ),
            (false, true) => format!("{branch} → {base_short}"),
            (false, false) => format!(
                "{branch} (workstream branch {}) → {base_short}",
                item.branch
            ),
        };
        let chip = div()
            .id("changes-branch")
            .relative()
            .flex()
            .min_w_0()
            .flex_1()
            .items_center()
            .gap(zpx(6.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(8.0))
            .h(zpx(25.0))
            .tooltip(tip(chip_title))
            .child(
                div()
                    .flex_none()
                    .text_color(if detached { t.warn_ink } else { t.ok })
                    .child(icon(Key::Branch, IconSize::Xs)),
            )
            .child(
                tail_first(if detached {
                    "detached HEAD".to_string()
                } else {
                    branch.clone()
                })
                .typed(Type::Meta)
                .text_color(t.ink),
            );
        let base_title = if retargeted {
            format!(
                "The PR targets {pr_base}; this workstream targets {} , click to change",
                item.base_branch
            )
        } else {
            format!("Merge target: {} , click to change", item.base_branch)
        };
        let base_button = tracked(
            "changes-base",
            div()
                .id("changes-base")
                .relative()
                .flex()
                .max_w_full()
                .items_center()
                .gap(zpx(4.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(match retargeted {
                    true => t.warn.opacity(0.4),
                    false => t.edge,
                })
                .bg(match retargeted {
                    true => t.warn.opacity(0.1),
                    false => t.panel,
                })
                .px(zpx(8.0))
                .h(zpx(25.0))
                .typed(Type::Meta)
                .text_color(match retargeted {
                    true => t.warn_ink,
                    false => t.ink,
                })
                .when(!self.base_menu, |b| b.tooltip(tip(base_title)))
                .when(setting, |b| b.opacity(0.6).child(spinner(IconSize::Xs, &t)))
                .when(!setting, |b| {
                    b.cursor_pointer().hover(move |s| {
                        s.bg(match retargeted {
                            true => t.warn.opacity(0.2),
                            false => t.edge.opacity(0.5),
                        })
                    })
                })
                .child(tail_first(if retargeted {
                    pr_base.to_string()
                } else {
                    base_short.clone()
                }))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronDown, IconSize::Xs)),
                ),
        );
        let base = match setting {
            true => base_button.into_any_element(),
            false => self.base_popover(base_button, cx),
        };
        let upstream = view
            .git
            .upstream
            .clone()
            .filter(|u| u.behind > 0 && (u.ahead > 0 || branch != base_short))
            .map(|u| {
                let (label, title) = match u.ahead > 0 {
                    true => (
                        format!("↑{} ↓{}", u.ahead, u.behind),
                        format!("Diverged from {}; rebase or merge in a terminal", u.name),
                    ),
                    false => (
                        format!("↓{}", u.behind),
                        format!(
                            "{} commit{} behind {}; Update fast-forwards them in",
                            u.behind,
                            plural(u.behind as usize),
                            u.name
                        ),
                    ),
                };
                div()
                    .id("changes-upstream")
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.warn.opacity(0.4))
                    .bg(t.warn.opacity(0.1))
                    .px(zpx(6.0))
                    .h(zpx(25.0))
                    .typed(Type::Meta)
                    .tabular()
                    .text_color(t.warn_ink)
                    .tooltip(tip(title))
                    .child(label)
            });
        let base_error = self.calls.set_base.failed().map(|e| {
            dismissible(
                "changes-set-base-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.set_base, cx)),
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .child(tracked("changes-branch", chip))
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child("→"),
                    )
                    .child(
                        div()
                            .relative()
                            .min_w_0()
                            .max_w(relative(0.45))
                            .flex_none()
                            .child(base),
                    )
                    .children(upstream),
            )
            .children(base_error)
    }

    /// The base button's "Target branch" menu.
    fn base_popover(&self, button: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("changes-base-menu")
            .anchor(Anchor::TopRight)
            .open(self.base_menu)
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| this.base_menu(*open, cx));
            })
            .w(zpx(224.0))
            .p(zpx(4.0))
            .rounded(zpx(6.0))
            .border_color(t.edge)
            .bg(t.panel)
            .trigger(trigger(button))
            .content(move |_, _, cx| base_menu_content(&weak, cx))
            .into_any_element()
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
                    .child(pane.label()),
            )
        });
        let dim = |n: String| badge(n, t.edge.opacity(0.6), t.ink_dim);
        let count = match self.pane {
            Pane::Changes => Some(dim(self.changed(cx).to_string())),
            Pane::Memory => self
                .memory
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .map(|m| match m.key_check {
                    MemoryKeyCheck::Mismatch => badge("!", t.warn.opacity(0.15), t.warn_ink),
                    _ => dim(m.files.len().to_string()),
                }),
            Pane::Commits | Pane::Files => None,
        };
        let refreshing = self.refreshing(cx);
        let review = (!self.folder).then(|| {
            tracked(
                "changes-review",
                icon_button("changes-review", false, false, cx)
                    .tooltip(tip("Review changes"))
                    .child(icon(Key::Review, IconSize::Sm))
                    .on_click(cx.listener(|this, _, _, cx| this.open_review(cx))),
            )
        });
        let memory = tracked(
            "changes-memory",
            icon_button("changes-memory", self.pane == Pane::Memory, false, cx)
                .tooltip(tip("Project memory"))
                .child(icon(Key::Tip, IconSize::Sm))
                .on_click(cx.listener(|this, _, _, cx| this.show(Pane::Memory, cx))),
        );
        let refresh = tracked(
            "changes-refresh",
            icon_button("changes-refresh", false, refreshing, cx)
                .tooltip(tip("Refresh"))
                .child(busy_glyph(refreshing, Key::Sync, IconSize::Sm, &t))
                .when(!refreshing, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| this.refresh_pane(cx)))
                }),
        );
        div()
            .h(zpx(36.0))
            .flex_none()
            .px(zpx(12.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(div().flex().items_center().gap(zpx(4.0)).children(tabs))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .children(count)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .children(review)
                            .child(memory)
                            .child(refresh),
                    ),
            )
    }

    fn card(title: &'static str, tone: Hsla, body: impl IntoElement, t: &Tokens) -> AnyElement {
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
                    .text_color(tone)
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

    fn ensure_trees(&mut self, cx: &App) {
        if self
            .cached_trees
            .as_ref()
            .is_some_and(|c| c.rev == self.status_rev)
        {
            return;
        }
        let Some(status) = self.git_status(cx) else {
            return;
        };
        let unstaged = build_tree(&status.unstaged);
        let staged = build_tree(&status.staged);
        #[cfg(test)]
        self.tree_builds.set(self.tree_builds.get() + 1);
        self.cached_trees = Some(CachedTrees {
            rev: self.status_rev,
            unstaged,
            staged,
        });
    }

    fn push_tree_items(
        node: &TreeNode,
        prefix: &str,
        depth: usize,
        staged: bool,
        collapsed: &BTreeSet<(bool, String)>,
        entries: &[GitFileEntry],
        out: &mut (Vec<ChangeRow>, Vec<String>),
    ) {
        let side = if staged { "s" } else { "u" };
        for ((_, _, Reverse(name)), child) in &node.children {
            let path = match prefix {
                "" => name.clone(),
                prefix => format!("{prefix}/{name}"),
            };
            match child.entry.filter(|_| child.children.is_empty()) {
                Some(index) => {
                    let entry_path = entries
                        .get(index)
                        .map(|e| e.path.as_str())
                        .unwrap_or_default();
                    out.1.push(format!("f:{side}:{depth}:{entry_path}"));
                    out.0.push(ChangeRow::File {
                        staged,
                        index,
                        depth,
                        leaf_only: true,
                    });
                }
                None => {
                    let open = !collapsed.contains(&(staged, path.clone()));
                    out.1.push(format!("d:{side}:{depth}:{open}:{path}"));
                    out.0.push(ChangeRow::TreeDir {
                        staged,
                        name: name.clone(),
                        path: path.clone(),
                        open,
                        depth,
                    });
                    if open {
                        Self::push_tree_items(
                            child,
                            &path,
                            depth + 1,
                            staged,
                            collapsed,
                            entries,
                            out,
                        );
                    }
                }
            }
        }
    }

    fn sync_changes_list(&mut self, cx: &App) {
        let docs: Vec<(String, &'static str)> = self
            .docs
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .into_iter()
            .flatten()
            .filter_map(|d| doc_kind(&d.doc_path).map(|k| (d.doc_path.clone(), k)))
            .collect();
        let has_docs = !docs.is_empty();
        let mut items: Vec<ChangeRow> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        if has_docs {
            let open = !self.docs_collapsed(cx);
            keys.push(format!("docs:{open}:{}", docs.len()));
            items.push(ChangeRow::DocsCard(docs));
        }
        let status_error = self
            .status
            .as_ref()
            .and_then(|q| q.read(cx).error().cloned());
        let has_status_source = self.status.is_some() || self.git_status(cx).is_some();
        if let Some(err) = status_error {
            keys.push(format!("err:{}", err.message));
            items.push(ChangeRow::Error(err));
        } else if !has_status_source {
            // Folder workstream has no git status.
        } else if let Some(status) = self.git_status(cx) {
            if status.staged.is_empty() && status.unstaged.is_empty() {
                keys.push("empty-card".into());
                items.push(ChangeRow::EmptyCard);
            } else {
                if self.layout == Layout::Tree {
                    self.ensure_trees(cx);
                }
                let Some(status) = self.git_status(cx) else {
                    return;
                };
                keys.push(format!("toggle:{}:{has_docs}", self.layout.name()));
                items.push(ChangeRow::LayoutToggle { spaced: has_docs });
                for (staged, entries) in [(false, &status.unstaged), (true, &status.staged)] {
                    let side = if staged { "s" } else { "u" };
                    keys.push(format!("head:{side}:{}", entries.len()));
                    items.push(ChangeRow::SectionHead {
                        staged,
                        count: entries.len(),
                        spaced: true,
                    });
                    if entries.is_empty() {
                        keys.push(format!("empty:{side}"));
                        items.push(ChangeRow::SectionEmpty);
                    } else {
                        match self.layout {
                            Layout::List => {
                                for (index, e) in entries.iter().enumerate() {
                                    keys.push(format!("l:{side}:{}", e.path));
                                    items.push(ChangeRow::File {
                                        staged,
                                        index,
                                        depth: 0,
                                        leaf_only: false,
                                    });
                                }
                            }
                            Layout::Tree => {
                                if let Some(trees) = &self.cached_trees {
                                    let root = if staged {
                                        &trees.staged
                                    } else {
                                        &trees.unstaged
                                    };
                                    let mut out =
                                        (std::mem::take(&mut items), std::mem::take(&mut keys));
                                    Self::push_tree_items(
                                        root,
                                        "",
                                        0,
                                        staged,
                                        &self.collapsed,
                                        entries,
                                        &mut out,
                                    );
                                    (items, keys) = out;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            keys.push("loading".into());
            items.push(ChangeRow::Loading);
        }
        if let Some((range, count)) = changed_span(&self.changes_keys, &keys) {
            self.changes_list.splice(range, count);
        }
        self.changes_items = items;
        self.changes_keys = keys;
    }

    fn render_changes_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_changes_list(cx);
        let panel = cx.entity();
        #[cfg(test)]
        let built = self.built_change_rows.clone();
        list(self.changes_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let this = panel.read(cx);
            let Some(item) = this.changes_items.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            built.set(built.get() + 1);
            match item {
                ChangeRow::DocsCard(docs) => this.docs_card(docs, &panel, cx),
                ChangeRow::Loading => loading(&t),
                ChangeRow::Error(e) => note_for(e, cx).into_any_element(),
                ChangeRow::EmptyCard => Self::card(
                    "No changes yet",
                    t.ink,
                    "Edits in this workstream's worktree show up here.",
                    &t,
                ),
                ChangeRow::LayoutToggle { spaced } => {
                    let el = this.layout_toggle(&panel, cx);
                    if *spaced {
                        div().mt(zpx(12.0)).child(el).into_any_element()
                    } else {
                        el
                    }
                }
                ChangeRow::SectionHead {
                    staged,
                    count,
                    spaced,
                } => this.section_head(*staged, *count, *spaced, &panel, cx),
                ChangeRow::SectionEmpty => div()
                    .px(zpx(4.0))
                    .pb(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("Nothing here.")
                    .into_any_element(),
                ChangeRow::TreeDir {
                    staged,
                    name,
                    path,
                    open,
                    depth,
                } => Self::tree_dir(name, path, *open, *depth, *staged, &panel, cx),
                ChangeRow::File {
                    staged,
                    index,
                    depth,
                    leaf_only,
                } => {
                    let entry = this.git_status(cx).and_then(|s| {
                        let slice = if *staged { &s.staged } else { &s.unstaged };
                        slice.get(*index)
                    });
                    match entry {
                        Some(e) => {
                            let label = renamed_label(&e.path, e.old_path.as_deref(), *leaf_only);
                            this.file_row(e, *staged, *depth, label, &panel, cx)
                        }
                        None => div().into_any_element(),
                    }
                }
            }
        })
        .flex_1()
        .min_h_0()
        .p(zpx(12.0))
        .into_any_element()
    }

    /// The List and Tree segments.
    fn layout_toggle(&self, panel: &Entity<Self>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let segments = [Layout::List, Layout::Tree].into_iter().map(|layout| {
            let id = format!("changes-view:{}", layout.name());
            let on = self.layout == layout;
            let weak = panel.downgrade();
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .px(zpx(8.0))
                    .py(zpx(2.0))
                    .map(|b| match layout {
                        Layout::List => b.rounded_l(zpx(5.0)),
                        Layout::Tree => b.rounded_r(zpx(5.0)),
                    })
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |b| b.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.layout = layout;
                            cx.notify();
                        });
                    })
                    .child(match layout {
                        Layout::List => "List",
                        Layout::Tree => "Tree",
                    }),
            )
        });
        div()
            .flex()
            .justify_end()
            .child(
                div()
                    .flex()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .children(segments),
            )
            .into_any_element()
    }

    /// `DocsSection`, collapsible.
    fn docs_card(
        &self,
        docs: &[(String, &'static str)],
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = !self.docs_collapsed(cx);
        let label = format!(
            "{} documents, {}",
            if open { "Hide" } else { "Show" },
            docs.len()
        );
        let toggle_weak = panel.downgrade();
        let head = tracked(
            "changes-docs-toggle",
            div()
                .id("changes-docs-toggle")
                .relative()
                .flex()
                .w_full()
                .items_center()
                .px(zpx(4.0))
                .when(open, |el| el.pb(zpx(6.0)))
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink))
                .tooltip(tip(label))
                .on_click(move |_, _, cx| {
                    let _ = toggle_weak.update(cx, |this, cx| this.toggle_docs(cx));
                })
                .child(
                    div()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Documents"),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex()
                        .w(zpx(12.0))
                        .flex_none()
                        .justify_center()
                        .child(icon(
                            if open {
                                Key::ChevronDown
                            } else {
                                Key::ChevronRight
                            },
                            IconSize::Xs,
                        )),
                ),
        );
        let rows: Vec<AnyElement> = match open {
            false => Vec::new(),
            true => docs
                .iter()
                .map(|(path, kind)| {
                    let id = format!("changes-doc:{path}");
                    let spec = TabSpec::keyed(DOC, path.clone(), doc_title(path));
                    let (bg, ink) = doc_tone(kind, &t);
                    let weak = panel.downgrade();
                    tracked(
                        id.clone(),
                        div()
                            .id(SharedString::from(id))
                            .relative()
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(zpx(8.0))
                            .rounded(zpx(6.0))
                            .px(zpx(6.0))
                            .py(zpx(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.5)))
                            .tooltip(tip(path.clone()))
                            .child(icon(Key::File, IconSize::Xs))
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
                                    .flex_none()
                                    .px(zpx(6.0))
                                    .py(zpx(2.0))
                                    .rounded(zpx(4.0))
                                    .bg(bg)
                                    .typed(Type::UiSm)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child(*kind),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.open_tab(spec.clone(), cx));
                            }),
                    )
                    .into_any_element()
                })
                .collect(),
        };
        div()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(zpx(8.0))
            .child(head)
            .when(!rows.is_empty(), |el| {
                el.child(div().flex().flex_col().gap(zpx(2.0)).children(rows))
            })
            .into_any_element()
    }

    fn section_head(
        &self,
        staged: bool,
        count: usize,
        spaced: bool,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let (title, all_label, all_id) = if staged {
            ("STAGED", "Unstage all", "changes-unstage-all")
        } else {
            ("UNSTAGED", "Stage all", "changes-stage-all")
        };
        let weak = panel.downgrade();
        div()
            .when(spaced, |el| el.mt(zpx(12.0)))
            .mb(zpx(4.0))
            .px(zpx(4.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(format!("{title} {count}")),
            )
            .when(count > 0, |el| {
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
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let paths: Vec<String> = this
                                    .git_status(cx)
                                    .map(|s| {
                                        let list = if staged { &s.staged } else { &s.unstaged };
                                        list.iter().map(|e| e.path.clone()).collect()
                                    })
                                    .unwrap_or_default();
                                if !paths.is_empty() {
                                    this.git(!staged, paths, window, cx);
                                }
                            });
                        })
                        .child(all_label),
                ))
            })
            .into_any_element()
    }

    fn tree_dir(
        name: &str,
        path: &str,
        open: bool,
        depth: usize,
        staged: bool,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change-dir:{side}:{path}");
        let key = (staged, path.to_string());
        let weak = panel.downgrade();
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(4.0))
                .pl(indent(depth, 6.))
                .pr(zpx(0.0))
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
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(name.to_string()),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if !this.collapsed.remove(&key) {
                            this.collapsed.insert(key.clone());
                        }
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
    }

    fn file_row(
        &self,
        entry: &GitFileEntry,
        staged: bool,
        depth: usize,
        label: String,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change:{side}:{}", entry.path);
        let toggle_id = format!("change-toggle:{side}:{}", entry.path);
        let group = SharedString::from(format!("{id}-row"));
        let (sign, color) = glyph(&entry.change, &t);
        let at = if staged { At::Staged } else { At::Working };
        let key = DiffKey {
            at,
            path: entry.path.clone(),
        };
        let path = entry.path.clone();
        let panel_menu = panel.clone();
        let toggle = {
            let path = path.clone();
            let weak = panel.downgrade();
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
                    .tooltip(tip(if staged { "Unstage" } else { "Stage" }))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |this, cx| {
                            this.git(!staged, vec![path.clone()], window, cx)
                        });
                    })
                    .child(icon(
                        if staged { Key::ArrowUp } else { Key::ArrowDown },
                        IconSize::Sm,
                    )),
            )
        };
        let menu_key = key.clone();
        let open_weak = panel.downgrade();
        let el = row(SharedString::from(id.clone()), Tier::Compact, cx)
            .group(group)
            .gap(zpx(8.0))
            .pl(indent(depth, 6.))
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
            .child(file_icon(&entry.path, &t))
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
            .on_click(move |_, _, cx| {
                let _ = open_weak.update(cx, |this, cx| this.open_diff(key.clone(), cx));
            })
            .context_menu(move |menu, _, _| {
                let item = |id: &'static str, label: &'static str| {
                    PopupMenuItem::element(move |_, _| tracked(id, div().relative().child(label)))
                };
                let (p1, p2, p3) = (panel_menu.clone(), panel_menu.clone(), panel_menu.clone());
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

    /// `MemoryList`.
    fn render_memory(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let read = self.memory.as_ref().map(|q| {
            let q = q.read(cx);
            (q.last().cloned(), q.error().cloned())
        });
        let memory = match read {
            None | Some((None, None)) => return vec![loading(&t)],
            Some((_, Some(e))) => return vec![note_for(&e, cx).into_any_element()],
            Some((Some(memory), None)) => memory,
        };
        let body = match memory {
            m if m.key_check == MemoryKeyCheck::Mismatch => Self::card(
                "Memory unavailable",
                t.warn_ink,
                "This Claude Code version keeps project files somewhere hyprlayer does not compute, so memory is hidden here and codex tabs get none. Claude tabs still read and write it.",
                &t,
            ),
            m if m.files.is_empty() => Self::card(
                "No memory yet",
                t.ink,
                mono(
                    "When auto-memory is on, Claude Code writes notes to ",
                    &m.dir,
                    ", and codex tabs read the index when they start.",
                ),
                &t,
            ),
            m => self.memory_rows(m, cx),
        };
        vec![body]
    }

    fn memory_rows(&self, memory: ProjectMemory, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rows = memory.files.into_iter().map(|file| {
            let id = format!("changes-memory-file:{}", file.path);
            let spec = TabSpec::keyed(DOC, file.path.clone(), file.name.clone());
            tracked(
                id.clone(),
                row(SharedString::from(id), Tier::Compact, cx)
                    .gap(zpx(8.0))
                    .px(zpx(8.0))
                    .tooltip(tip(file.path))
                    .child(icon(Key::File, IconSize::Xs))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Ui)
                            .text_color(t.ink)
                            .child(file.name),
                    )
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(compact_age(file.mtime_ms)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx))),
            )
            .into_any_element()
        });
        div().children(rows.collect::<Vec<_>>()).into_any_element()
    }

    fn sync_commits_list(&mut self, cx: &App) {
        let mut items: Vec<CommitRow> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let error = self
            .commits
            .as_ref()
            .and_then(|q| q.read(cx).error().cloned());
        let has_source = self.commits.is_some() || self.commits_slice(cx).is_some();
        if let Some(e) = error {
            keys.push(format!("err:{}", e.message));
            items.push(CommitRow::Error(e));
        } else if !has_source {
            // Commits query not started yet.
        } else if let Some(commits) = self.commits_slice(cx) {
            let (base, ahead) = self
                .view(cx)
                .map(|v| (v.item.base_branch, v.git.base.ahead as usize))
                .unzip();
            if commits.is_empty() {
                let base = base.unwrap_or_else(|| "its base branch".into());
                keys.push(format!("empty:{base}"));
                items.push(CommitRow::EmptyCard(base));
            } else {
                for (index, c) in commits.iter().enumerate() {
                    let open = self.expanded.contains(&c.sha);
                    keys.push(format!("c:{}:{open}", c.sha));
                    items.push(CommitRow::Commit { index });
                    if open {
                        let read = self.commit_files.get(&c.sha).map(|q| {
                            let q = q.read(cx);
                            (q.last().map(Vec::len), q.error().cloned())
                        });
                        match read {
                            None | Some((None, None)) => {
                                keys.push(format!("cf-load:{}", c.sha));
                                items.push(CommitRow::FilesLoading);
                            }
                            Some((_, Some(e))) => {
                                keys.push(format!("cf-err:{}:{}", c.sha, e.message));
                                items.push(CommitRow::FilesError(e));
                            }
                            Some((Some(0), None)) => {
                                keys.push(format!("cf-empty:{}", c.sha));
                                items.push(CommitRow::FilesEmpty);
                            }
                            Some((Some(len), None)) => {
                                for file_idx in 0..len {
                                    keys.push(format!("cf:{}:{file_idx}", c.sha));
                                    items.push(CommitRow::CommitFile {
                                        commit_idx: index,
                                        file_idx,
                                    });
                                }
                            }
                        }
                    }
                }
                if let Some(total) =
                    ahead.filter(|&total| commits.len() == LISTED_COMMITS && total > LISTED_COMMITS)
                {
                    let base = base.unwrap_or_else(|| "<base>".into());
                    keys.push(format!("more:{total}:{base}"));
                    items.push(CommitRow::MoreFooter { total, base });
                }
            }
        } else {
            keys.push("loading".into());
            items.push(CommitRow::Loading);
        }
        if let Some((range, count)) = changed_span(&self.commits_keys, &keys) {
            self.commits_list.splice(range, count);
        }
        self.commits_items = items;
        self.commits_keys = keys;
    }

    fn render_commits_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_commits_list(cx);
        let panel = cx.entity();
        #[cfg(test)]
        let built = self.built_commit_rows.clone();
        list(self.commits_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let this = panel.read(cx);
            let Some(item) = this.commits_items.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            built.set(built.get() + 1);
            match item {
                CommitRow::Loading => loading(&t),
                CommitRow::Error(e) => note_for(e, cx).into_any_element(),
                CommitRow::EmptyCard(base) => Self::card(
                    "No commits yet",
                    t.ink,
                    mono(
                        "Commits this workstream adds on top of ",
                        base,
                        " show up here.",
                    ),
                    &t,
                ),
                CommitRow::Commit { index } => {
                    match this.commits_slice(cx).and_then(|c| c.get(*index)) {
                        Some(c) => this.commit_row(c, &panel, cx),
                        None => div().into_any_element(),
                    }
                }
                CommitRow::FilesLoading => div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .child(spinner(IconSize::Xs, &t))
                    .into_any_element(),
                CommitRow::FilesError(e) => div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .child(note_for(e, cx))
                    .into_any_element(),
                CommitRow::FilesEmpty => div()
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .pb(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("No files changed.")
                    .into_any_element(),
                CommitRow::CommitFile {
                    commit_idx,
                    file_idx,
                } => {
                    let entry = this
                        .commits_slice(cx)
                        .and_then(|c| c.get(*commit_idx))
                        .and_then(|c| {
                            let file = this
                                .commit_files
                                .get(&c.sha)?
                                .read(cx)
                                .last()?
                                .get(*file_idx)?;
                            Some((c.sha.as_str(), file))
                        });
                    match entry {
                        Some((sha, f)) => this.commit_file(sha, f, &panel, cx),
                        None => div().into_any_element(),
                    }
                }
                CommitRow::MoreFooter { total, base } => div()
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
                    .into_any_element(),
            }
        })
        .flex_1()
        .min_h_0()
        .p(zpx(12.0))
        .into_any_element()
    }

    fn commit_row(&self, commit: &CommitEntry, panel: &Entity<Self>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let open = self.expanded.contains(&commit.sha);
        let id = format!("commit:{}", commit.sha);
        let sha = commit.sha.clone();
        let weak = panel.downgrade();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(8.0))
                .pl(zpx(6.0))
                .pr(zpx(4.0))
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
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.expand(sha.clone(), cx));
                }),
        );
        let meta = div()
            .pl(zpx(26.0))
            .pb(zpx(4.0))
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(commit.author.clone())
            .child("·")
            .child(relative_time(commit.time_ms));
        div().child(head).child(meta).into_any_element()
    }

    fn commit_file(
        &self,
        sha: &str,
        entry: &GitFileEntry,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = format!("commit-file:{sha}:{}", entry.path);
        let (sign, color) = glyph(&entry.change, &t);
        let key = DiffKey {
            at: At::Commit(sha.to_string()),
            path: entry.path.clone(),
        };
        let weak = panel.downgrade();
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(8.0))
                .pl(zpx(26.0))
                .pr(zpx(4.0))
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
                .child(file_icon(&entry.path, &t))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(renamed_label(&entry.path, entry.old_path.as_deref(), false)),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_diff(key.clone(), cx));
                }),
        )
        .into_any_element()
    }

    fn render_dir(&self, path: &str, depth: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(query) = self.dirs.get(path) else {
            return Vec::new();
        };
        let (entries, error) = {
            let q = query.read(cx);
            (q.last().cloned(), q.error().cloned())
        };
        match (entries, error) {
            (None, None) => vec![div()
                .py(zpx(4.0))
                .pl(indent(depth, 8.))
                .child(spinner(IconSize::Xs, &t))
                .into_any_element()],
            (_, Some(e)) => vec![div()
                .px(zpx(4.0))
                .py(zpx(4.0))
                .child(note_for(&e, cx))
                .into_any_element()],
            (Some(entries), None) => entries
                .into_iter()
                .flat_map(|entry| self.dir_entry(entry, depth, cx))
                .collect(),
        }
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
                    .pr(zpx(0.0))
                    .tooltip(tip(entry.path.clone()))
                    .child(file_icon(&entry.name, &t))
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
                .pr(zpx(0.0))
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, TestAppContext};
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

    fn setup_panel(
        cx: &mut TestAppContext,
    ) -> (Entity<ChangesPanel>, &mut gpui::VisualTestContext) {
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
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, vcx) = cx.add_window_view(|_, _| EmptyRoot);
        let panel = vcx.update(|_, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let services = Services {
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
}
