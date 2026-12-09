//! The workstream page's changes sidebar (`GitPanel`, `ChangesPanel`, `CommitsPanel`): a git
//! header with the PR card, Commit and Ship, then Changes, Commits, Files and Memory. Stage, unstage
//! and discard run only on a click, and discard asks first. A folder workstream shows Files and Memory.

mod checks;
mod commit;
mod merge;
pub mod ship;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity,
    FontWeight, Global, HighlightStyle, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, WeakEntity, Window,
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
    discarding: bool,
    discard_error: Option<UiError>,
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
        let (ws, sessions) = (workstream.to_string(), nav.sessions.clone());
        let settings = nav.services.settings.clone();
        nav.changes =
            Some(cx.new(|cx| ChangesPanel::new(services, ws, folder, sessions, settings, cx)));
    }
    if !shows(nav) {
        // The Lead panel's host poll stops with the panel, except while the drawer still shows it.
        if nav.drawer != Some(Drawer::Diff) {
            nav.lead.stop_host();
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
            nav.lead.stop_host();
            plan_panel(nav, workstream, cx)?
        }
        AsideView::Goal => {
            nav.lead.stop_host();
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
        Some((project, lead)) => nav.render_lead_panel(&project, &lead, cx),
        // `useHostStats` stops with the panel, as the dock's own hidden state stops it.
        None => {
            nav.lead.stop_host();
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
type TreeKey<'a> = (bool, String, Reverse<&'a str>);

fn tree_key(name: &str, file: bool) -> TreeKey<'_> {
    (file, name.to_lowercase(), Reverse(name))
}

/// `buildTree`: a changed file at each leaf.
#[derive(Default)]
struct Node<'a> {
    entry: Option<&'a GitFileEntry>,
    children: BTreeMap<TreeKey<'a>, Node<'a>>,
}

fn build_tree(entries: &[GitFileEntry]) -> Node<'_> {
    entries.iter().fold(Node::default(), |mut root, entry| {
        let parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty()).collect();
        if let Some((leaf, dirs)) = parts.split_last() {
            let parent = dirs.iter().fold(&mut root, |node, dir| {
                node.children.entry(tree_key(dir, false)).or_default()
            });
            parent
                .children
                .entry(tree_key(leaf, true))
                .or_default()
                .entry = Some(entry);
        }
        root
    })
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
    fn new(
        services: Services,
        workstream: String,
        folder: bool,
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
                cx.default_global::<GateMoved>();
                this.checks.update(cx, |_, cx| cx.notify());
            }),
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
            discarding: false,
            discard_error: None,
            sessions,
            pr,
            review: None,
            history,
            checks,
            _subscriptions: subscriptions,
        };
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
        for q in self.dirs.values() {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    /// `invalidateWorktreeGit`, the lists' ahead, behind and dirty counts included, and the PR
    /// lookup when `pr`.
    fn reread_git(&mut self, pr: bool, cx: &mut Context<Self>) {
        self.refresh(cx);
        if let Some(nav) = self.services.nav.upgrade() {
            let lists = nav.read(cx).workstreams.clone();
            lists.update(cx, |q, cx| q.invalidate(cx));
        }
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
            cx.spawn(async move |_, cx| {
                for _ in 0..SEND_TICKS {
                    let sent = cx.update(|cx| {
                        let model =
                            live::get(&session, cx).filter(|m| m.read(cx).entry().is_some())?;
                        model.update(cx, |m, cx| {
                            m.send_message(text.clone(), vec![], None, false, cx)
                        });
                        Some(())
                    });
                    if sent.is_some() {
                        return;
                    }
                    cx.background_executor().timer(SEND_TICK).await;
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
        let settings = self
            .services
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).services.settings.read(cx).view());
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
            (q.last().cloned(), q.error().cloned())
        });
        let body = match status {
            None => Vec::new(),
            Some((None, None)) => vec![loading(&t)],
            Some((_, Some(e))) => vec![note_for(&e, cx).into_any_element()],
            Some((Some(status), None))
                if status.staged.is_empty() && status.unstaged.is_empty() =>
            {
                vec![Self::card(
                    "No changes yet",
                    t.ink,
                    "Edits in this workstream's worktree show up here.",
                    &t,
                )]
            }
            Some((Some(status), None)) => vec![
                self.layout_toggle(cx),
                self.section(false, &status.unstaged, cx),
                self.section(true, &status.staged, cx),
            ],
        };
        docs.into_iter().chain(body).collect()
    }

    /// The List and Tree segments.
    fn layout_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let segments = [Layout::List, Layout::Tree].into_iter().map(|layout| {
            let id = format!("changes-view:{}", layout.name());
            let on = self.layout == layout;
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.layout = layout;
                        cx.notify();
                    }))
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
    fn docs_card(&self, docs: Vec<(String, &'static str)>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = !self.docs_collapsed(cx);
        let label = format!(
            "{} documents, {}",
            if open { "Hide" } else { "Show" },
            docs.len()
        );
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
                .on_click(cx.listener(|this, _, _, cx| this.toggle_docs(cx)))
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
                .into_iter()
                .map(|(path, kind)| {
                    let id = format!("changes-doc:{path}");
                    let spec = TabSpec::keyed(DOC, path.clone(), doc_title(&path));
                    let (bg, ink) = doc_tone(kind, &t);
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
                            .tooltip(tip(path))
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
                                    .child(kind),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx)),
                            ),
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
        let rows: Vec<AnyElement> = match (entries.is_empty(), self.layout) {
            (true, _) => vec![div()
                .px(zpx(4.0))
                .pb(zpx(4.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim.opacity(0.7))
                .child("Nothing here.")
                .into_any_element()],
            (false, Layout::List) => entries
                .iter()
                .map(|e| {
                    let label = renamed_label(&e.path, e.old_path.as_deref(), false);
                    self.file_row(e, staged, 0, label, cx)
                })
                .collect(),
            (false, Layout::Tree) => self.tree_rows(&build_tree(entries), "", 0, staged, cx),
        };
        div().child(head).children(rows).into_any_element()
    }

    /// `TreeLevel`.
    fn tree_rows(
        &self,
        node: &Node,
        prefix: &str,
        depth: usize,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        node.children
            .iter()
            .flat_map(|((_, _, Reverse(name)), child)| {
                let path = match prefix {
                    "" => name.to_string(),
                    prefix => format!("{prefix}/{name}"),
                };
                match child.entry.filter(|_| child.children.is_empty()) {
                    Some(e) => {
                        let label = renamed_label(&e.path, e.old_path.as_deref(), true);
                        vec![self.file_row(e, staged, depth, label, cx)]
                    }
                    None => {
                        let open = !self.collapsed.contains(&(staged, path.clone()));
                        let head = self.tree_dir(name, &path, open, depth, staged, cx);
                        let inner = match open {
                            true => self.tree_rows(child, &path, depth + 1, staged, cx),
                            false => Vec::new(),
                        };
                        std::iter::once(head).chain(inner).collect()
                    }
                }
            })
            .collect()
    }

    fn tree_dir(
        &self,
        name: &str,
        path: &str,
        open: bool,
        depth: usize,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change-dir:{side}:{path}");
        let key = (staged, path.to_string());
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
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.collapsed.remove(&key) {
                        this.collapsed.insert(key.clone());
                    }
                    cx.notify();
                })),
        )
        .into_any_element()
    }

    fn file_row(
        &self,
        entry: &GitFileEntry,
        staged: bool,
        depth: usize,
        label: String,
        cx: &mut Context<Self>,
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
                    .tooltip(tip(if staged { "Unstage" } else { "Stage" }))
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

    fn render_commits(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(query) = &self.commits else {
            return Vec::new();
        };
        let (commits, error) = {
            let q = query.read(cx);
            (q.last().cloned(), q.error().cloned())
        };
        let commits = match (commits, error) {
            (None, None) => return vec![loading(&t)],
            (_, Some(e)) => return vec![note_for(&e, cx).into_any_element()],
            (Some(commits), None) => commits,
        };
        let (base, ahead) = self
            .view(cx)
            .map(|v| (v.item.base_branch, v.git.base.ahead as usize))
            .unzip();
        if commits.is_empty() {
            let base = base.unwrap_or_else(|| "its base branch".into());
            return vec![Self::card(
                "No commits yet",
                t.ink,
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
                .on_click(cx.listener(move |this, _, _, cx| this.expand(sha.clone(), cx))),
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
        let files: Vec<AnyElement> = if open {
            let read = self.commit_files.get(&commit.sha).map(|q| {
                let q = q.read(cx);
                (q.last().cloned(), q.error().cloned())
            });
            match read {
                None | Some((None, None)) => vec![div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .child(spinner(IconSize::Xs, &t))
                    .into_any_element()],
                Some((_, Some(e))) => vec![div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .child(note_for(&e, cx))
                    .into_any_element()],
                Some((Some(files), None)) if files.is_empty() => vec![div()
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .pb(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("No files changed.")
                    .into_any_element()],
                Some((Some(files), None)) => files
                    .iter()
                    .map(|f| self.commit_file(&commit.sha, f, cx))
                    .collect(),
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
                .on_click(cx.listener(move |this, _, _, cx| this.open_diff(key.clone(), cx))),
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
        let body = match self.pane {
            Pane::Changes => self.render_changes(cx),
            Pane::Commits => vec![div().children(self.render_commits(cx)).into_any_element()],
            Pane::Files => vec![div()
                .children(self.render_dir("", 0, cx))
                .into_any_element()],
            Pane::Memory => self.render_memory(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(tokens(cx).ink)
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
