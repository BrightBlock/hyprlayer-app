//! The navigation shell (`routes/Root.tsx` and `routes/ProjectPage.tsx`): the route and its back
//! stack, the sidebar, the page, the overlays and the status bar. One key context on the root
//! names every scope the route has, so a chord works wherever focus sits, as `runCommand` does.

mod goal;
mod workshop;
pub use workshop::OpenSettingsPage;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    SharedString, StyleRefinement, Styled as _, Subscription, Task, WeakEntity, Window, deferred,
    div,
};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::editors::{self, EditorTarget};
use hyprlayer_client::error::AppError;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{LeadQueueItem, LeadView, PtyAgent, SessionOrigin, SessionState};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use hyprlayer_ui::keys;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{Anchors, Carry, tracked};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::appearance::Appearance;
use crate::config::Editors;
use crate::connection::{Connection, Notice, Status};
use crate::effects;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::account::AccountButton;
use crate::features::archive::ArchivePanel;
use crate::features::board::BoardView;
use crate::features::dashboard::{self, Dashboard};
use crate::features::hosts::{Hosts, HostsEvent};
use crate::features::lead::chat::{PastLead, is_lead_title};
use crate::features::lead::phase::{DockEvent, DockPhase};
use crate::features::lead::reviews::LeadReviews;
use crate::features::lead::threads::LeadThreads;
use crate::features::lead::{LeadDockOverlay, LeadDockProps, LeadDockView};
use crate::features::library::{Leave, Library};
use crate::features::open_in::OpenIn;
use crate::features::projects::add::{AddProject, Mode as AddMode};
use crate::features::projects::settings::ProjectSettings;
use crate::features::projects::{RAIL_W, Sidebar, SidebarDrawer, SidebarProps};
use crate::features::quick_settings::QuickSettings;
use crate::features::scripts::Scripts;
use crate::features::search::SearchPalette;
use crate::features::session::drafts::{self, SavedDrafts};
use crate::features::session::drawer as subagents;
use crate::features::session::subagents::Ask;
use crate::features::session::tab::SessionTab;
use crate::features::session::tasks;
use crate::features::session_extras;
use crate::features::settings::reauth::Reauth;
use crate::features::settings::{Section, SettingsPage};
use crate::features::system::System;
use crate::features::system::notices::untell_all;
use crate::features::terminal::{AgentState, Detected, Lifecycle, RestartAsked, TerminalView};
use crate::io::Io;
use crate::keymap::*;
use crate::query::{Query, fetch};
use crate::state::{ClientState, HostState, Toggles};
use crate::tabs::kinds::{self, Change, Redraft, TabPlace};
use crate::tabs::seed::{self, Seeds};
use crate::tabs::tree::{Dir, LEAD_CHAT, PAST_LEAD, Side, Tab, TabSpec, WsTabs};

pub mod drawer;
pub(crate) mod titlebar;
pub mod toast;

pub use toast::{Toast, Tone};

/// Search, Archive and the prompt palette: over `popover::PAGE_LAYER`'s panels, under the
/// dialogs they open, which start at 10.
const OVERLAY_LAYER: usize = 8;

pub use drawer::Drawer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddProjectMode {
    Clone,
    Disk,
    Create,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoardColumn {
    Planning,
    Implementing,
    Waiting,
    Review,
    Merged,
}

/// `pipelineColumnOf`: a live question, then the PR, then the stage; a closed PR didn't ship.
pub fn column_of(view: &WorkstreamView, waiting: bool) -> BoardColumn {
    if waiting {
        return BoardColumn::Waiting;
    }
    match view.item.observed_pr.map(|p| p.state) {
        Some(hyprlayer_core::pr::PrState::Merged) => return BoardColumn::Merged,
        Some(hyprlayer_core::pr::PrState::Closed) => return BoardColumn::Implementing,
        Some(hyprlayer_core::pr::PrState::Open) => return BoardColumn::Review,
        None if view.item.pr_number.is_some() => return BoardColumn::Review,
        None => {}
    }
    match view.item.stage {
        hyprlayer_models::Stage::Implement => BoardColumn::Implementing,
        hyprlayer_models::Stage::Validate
        | hyprlayer_models::Stage::Commit
        | hyprlayer_models::Stage::Ship
        | hyprlayer_models::Stage::Revise => BoardColumn::Review,
        // Untracked files don't count: a worktree's .envrc and thoughts/ would mark every one as started.
        hyprlayer_models::Stage::General if view.git.dirty > 0 || view.git.base.ahead > 0 => {
            BoardColumn::Implementing
        }
        _ => BoardColumn::Planning,
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    Keyboard,
    Notifications,
    Harnesses,
    Lead,
    AgentControl,
    Goals,
    /// Advanced held the multiplexer before it became CLI agents.
    #[serde(alias = "advanced")]
    CliAgents,
    Git,
    Storage,
    Servers,
    /// Shown as Tools.
    Binaries,
    About,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessTab {
    #[default]
    Claude,
    Codex,
    Antigravity,
    Opencode,
    Ollama,
}

impl From<hyprlayer_core::Harness> for HarnessTab {
    fn from(h: hyprlayer_core::Harness) -> Self {
        match h {
            hyprlayer_core::Harness::Claude => Self::Claude,
            hyprlayer_core::Harness::Codex => Self::Codex,
            hyprlayer_core::Harness::Antigravity => Self::Antigravity,
            hyprlayer_core::Harness::Opencode => Self::Opencode,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignedIn {
    Harness(HarnessTab),
    LeadCodex(String),
}

#[derive(Default)]
pub struct SignIns {
    pub latest: Option<SignedIn>,
}

impl Global for SignIns {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Library,
    Settings,
    Workshop,
    Project {
        path: String,
        /// The workstream shown; `None` shows the board.
        item: Option<String>,
    },
}

impl Route {
    pub fn project(path: &str) -> Self {
        Self::Project {
            path: path.to_string(),
            item: None,
        }
    }

    pub fn workstream(path: &str, id: &str) -> Self {
        Self::Project {
            path: path.to_string(),
            item: Some(id.to_string()),
        }
    }

    pub fn project_path(&self) -> Option<&str> {
        match self {
            Self::Project { path, .. } => Some(path),
            _ => None,
        }
    }

    pub fn item(&self) -> Option<&str> {
        match self {
            Self::Project { item, .. } => item.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn dump(&self) -> Value {
        match self {
            Self::Home => json!({ "page": "home" }),
            Self::Library => json!({ "page": "library" }),
            Self::Settings => json!({ "page": "settings" }),
            Self::Workshop => json!({ "page": "workshop" }),
            Self::Project { path, item } => {
                json!({ "page": if item.is_some() { "workstream" } else { "board" }, "project": path, "workstream": item })
            }
        }
    }
}

/// The shell layers Escape closes one at a time, newest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Drawer,
    Overlay,
    /// A title-bar popover: quick settings, open-in or the account menu.
    Popover,
    DetailPopover,
    Tour,
}

pub enum Overlay {
    Search(Entity<SearchPalette>),
    Archive(Entity<ArchivePanel>),
    Prompts(
        Entity<crate::features::prompts::PromptPalette>,
        Subscription,
    ),
}

/// What the shell tells the tour and the desktop about.
pub enum NavEvent {
    ProjectClicked(String),
    LeadMessaged(String),
    OpenSetup(hyprlayer_client::setup::SetupStart),
}

impl gpui::EventEmitter<NavEvent> for Navigation {}

pub type LeadQueue = Entity<Query<String, Vec<LeadQueueItem>>>;

/// A pane's tab scroller and the tab it last brought into view.
#[derive(Default)]
pub(crate) struct TabScroll {
    pub(crate) handle: gpui::ScrollHandle,
    pub(crate) shown: Option<u32>,
    pub(crate) glide: Option<crate::tabs::view::Glide>,
    /// The strip's width as last laid out, which a resize moves.
    pub(crate) width: Option<f32>,
    /// The active tab's width as last laid out, which a retitle moves.
    pub(crate) pill: Option<f32>,
    /// The width available to the strip inside its `flex_1` slot, less the trailing buttons.
    pub(crate) room: std::rc::Rc<std::cell::Cell<Option<gpui::Pixels>>>,
}
pub type PtyAgents = Entity<Query<String, Vec<PtyAgent>>>;

#[derive(PartialEq)]
struct Pill {
    model: Option<gpui::EntityId>,
    dot: Option<(SessionState, bool, Option<dashboard::fleet::Activity>)>,
    ask: Option<Ask>,
    stage: Option<hyprlayer_models::Stage>,
}

/// What a tab kind's view reaches the server and the shell through: `TabKind::open` runs while
/// `Navigation` renders, so it can't read it.
#[derive(Clone)]
pub struct ShellServices {
    pub nav: WeakEntity<Navigation>,
    pub connection: Entity<Connection>,
    pub io: Io,
}

impl Global for ShellServices {}

impl ShellServices {
    /// Runs `call`'s future on the io thread with the live client, then `done` on the foreground.
    pub fn call_in<E: 'static, T, Err, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut,
        done: impl FnOnce(&mut E, Result<T, UiError>, &mut Window, &mut Context<E>) + 'static,
        window: &mut Window,
        cx: &mut Context<E>,
    ) where
        T: Send + 'static,
        Err: Into<UiError> + Send + 'static,
        Fut: std::future::Future<Output = Result<T, Err>> + Send + 'static,
    {
        let fut = self.connection.read(cx).client().map(call);
        crate::services::call_in_on(
            &self.connection,
            &self.io,
            move |_| async move {
                match fut {
                    Some(fut) => fut.await.map_err(Into::into),
                    None => Err(UiError::disconnected()),
                }
            },
            done,
            window,
            cx,
        );
    }
}

pub struct Navigation {
    pub connection: Entity<Connection>,
    pub hosts: Entity<Hosts>,
    /// The desktop's own updates, which Settings › About draws.
    pub updates: Entity<crate::update::Updates>,
    pub io: Io,
    pub services: crate::services::Services,
    pub workshop: Option<Entity<crate::features::workshop::WorkshopPage>>,
    pub(super) workshop_sub: Option<Subscription>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
    /// The archive panel's restores, deletes and purge in flight, and its last failure.
    pub archive_work: crate::features::archive::ArchiveWork,
    pub leads: Entity<Query<(), Vec<LeadView>>>,
    pub seeds: Seeds,
    /// The shown workstream's newest written docs, for a tab's suggested chip.
    pub written: Option<crate::features::workstreams::Written>,
    pub lead_dock: Entity<LeadDockView>,
    pub(crate) lead_threads: Entity<LeadThreads>,
    pub(crate) lead_overlay: Entity<LeadDockOverlay>,
    pub scripts: Entity<Scripts>,
    /// The shown workstream's PR, which archives it once merged when Archive on merge is on.
    pub merge_watch: Option<crate::features::workstreams::MergeWatch>,
    /// The shown workstream's changes sidebar.
    pub changes: Option<Entity<crate::features::changes::ChangesPanel>>,
    pub(crate) kept_reads: Entity<crate::features::changes::KeptReads>,
    /// The aside's width and the pointer's x, in CSS px, when an edge drag started.
    pub aside_resize_from: Option<(f32, f32)>,
    pub sidebar_resize_from: Option<(f32, f32)>,
    pub(crate) panel_fold: Option<drawer::PanelFold>,
    panel_folds: usize,
    pub(crate) early_target: Option<crate::features::system::notices::PendingTarget>,
    pub bar_target_wait_limit: std::time::Duration,
    pub(crate) applying_target: bool,
    pub(crate) switching_server: bool,
    pub(crate) unposted: crate::features::system::notices::Unposted,
    /// `asideViewChosen`: the person picked an aside panel this run, so auto-open leaves it alone.
    pub aside_view_chosen: bool,
    /// `autoOpened`: the sessions whose plan has already opened the aside, once each per run.
    pub plan_auto_opened: HashSet<String>,
    /// `seenWithoutPlan`: sessions read whole with no plan, so the next one is a creation.
    pub plan_seen_without: HashSet<String>,
    /// The aside's Plan panel, kept while it stays the focused session's plan.
    pub plan_aside: Option<(
        crate::features::changes::PlanAsideKey,
        Entity<crate::features::plan::PlanView>,
    )>,
    /// The focused session's goal: the aside's Goal view and the status bar's chip.
    pub goal: Option<goal::GoalWatch>,
    pub goal_pick: Option<Entity<crate::features::goals::aside::GoalPick>>,
    /// `claimGoalAutoOpen`'s goals, each opened once.
    pub goal_auto_opened: HashSet<String>,
    pub reviewing: Option<String>,
    pub review: Option<Entity<crate::features::review::ReviewTab>>,
    /// `narrowDrawer`, open only while the window is narrow. Written through `set_drawer`.
    pub drawer: Option<Drawer>,
    /// `layer_seq` when the drawer last opened; only meaningful while it is open.
    drawer_at: u32,
    /// This frame's width in CSS px, and whether it is narrow and compact.
    viewport: (f32, bool, bool),
    title_room: titlebar::TitleRoom,
    /// The client frame's shadow insets and border, left plus right, in CSS px: zero when tiled.
    frame_sides: f32,
    page_scroll: gpui::ScrollHandle,
    pub route: Route,
    back: Vec<Route>,
    /// The page `lead.open` left for the board, which its next press returns to. Any other
    /// route change, or collapsing the dock by hand, forgets it.
    pub(crate) lead_return: bool,
    pub(crate) lead_past: Option<PastLead>,
    pub state: HostState,
    store: ClientState,
    pub appearance: Appearance,
    pub os: hyprlayer_ui::theme::Mode,
    /// The detected Omarchy palette, which the `omarchy` mode paints with; `Desktop` follows it.
    pub omarchy: Option<hyprlayer_core::omarchy::OmarchyTheme>,
    pub omarchy_bar: Entity<crate::omarchy_bar::OmarchyBar>,
    pub settings_view: Option<Entity<SettingsPage>>,
    pub library: Library,
    pub project_settings_dialog: Option<WeakEntity<ProjectSettings>>,
    pub dashboard: Entity<Dashboard>,
    pub quick_settings: Entity<QuickSettings>,
    pub account: Entity<AccountButton>,
    pub open_in: Entity<OpenIn>,
    pub lead_reviews: Entity<LeadReviews>,
    /// Quitting, Full Disk Access, diagnostics; it draws the quit dialog.
    pub system: Entity<System>,
    /// Open tabs' views by (workstream, tab id); dropped when the tab closes.
    views: HashMap<(String, u32), AnyView>,
    /// The focused pane's shown tab, which holds keyboard focus.
    pub(crate) shown: Option<(String, u32)>,
    /// Dedicated projects/workstreams sidebar entity.
    pub sidebar: Entity<Sidebar>,
    pub(crate) sidebar_drawer: Entity<SidebarDrawer>,
    sidebar_carry: Carry,
    pub(crate) last_items: HashMap<String, Option<String>>,
    /// Dedicated project board entity.
    pub board: Entity<BoardView>,
    pub(crate) board_carry: Carry,
    pub(crate) tab_activity_rev: u64,
    pub(crate) tabs_rev: u64,
    /// Written through `set_overlay`.
    pub overlay: Option<Overlay>,
    /// `layer_seq` when the overlay last opened; only meaningful while it is open.
    overlay_at: u32,
    /// Whether a title-bar popover was open last time one of them changed, and when it opened.
    popover: bool,
    popover_at: u32,
    detail_popover_at: u32,
    tour_at: u32,
    /// Counts up as each shell layer opens, so Escape can take the newest.
    layer_seq: u32,
    pub status_open: bool,
    /// Each pane's tab scroller.
    pub(crate) tab_scroll: HashMap<(String, u32), TabScroll>,
    /// The workstream and pane "Expand pane" shows alone.
    pub(crate) zoom: Option<(String, u32)>,
    /// Each pane's size as last laid out, which a menu or chord reads before the next frame.
    pub(crate) pane_sizes: crate::tabs::view::PaneSizes,
    /// Set while an agent split's handle is held.
    pub(crate) split_from: Option<crate::tabs::view::SplitFrom>,
    /// What each open agent tab's pill last painted, so only a change re-renders the shell.
    tab_pills: HashMap<(String, u32), Pill>,
    /// Repaints the tab strips while one glides.
    pub(crate) tab_glides: bool,
    /// The status bar's session controls entity.
    pub session_controls: Entity<crate::features::statusbar::SessionControls>,
    pub server_status: Entity<crate::features::statusbar::ServerStatus>,
    pub server_popover: Entity<crate::features::statusbar::ServerPopover>,
    pub(crate) branch_copied: Option<(String, Task<()>)>,
    pub toast: Option<toast::Shown>,
    /// When the link dropped, for the bar's "offline · Ns".
    pub lost_at: Option<Instant>,
    /// `workstreams.fetches()` when the route last moved to an item.
    route_read: u64,
    /// Workstreams some client is archiving, from `WorkstreamArchiving`.
    pub archiving: std::collections::BTreeSet<String>,
    pub stage_write: Option<Task<()>>,
    pub create_form: Option<WeakEntity<crate::features::workstreams::create::CreateWorkstream>>,
    /// The create dialog's reads by project, kept across opens.
    pub create_reads: HashMap<String, crate::features::workstreams::create::Reads>,
    pub rename_form: Option<WeakEntity<crate::features::workstreams::rename::RenameWorkstream>>,
    pub add_dialog: Option<WeakEntity<AddProject>>,
    pub add_reads: Option<crate::features::projects::add::Reads>,
    pub remove_dialog: Option<WeakEntity<crate::features::projects::remove::RemoveProject>>,
    /// Draws the status bar's Resume while a tour is paused.
    pub tour: Option<gpui::WeakEntity<crate::features::tour::Tour>>,
    /// The CLI config isn't ready, so the sidebar offers setup.
    pub setup_required: bool,
    pub(crate) focus: FocusHandle,
    /// A route change takes focus back: a hidden page's field would swallow the shell's keys.
    pub(crate) refocus: bool,
    /// The key going down is the OS repeating a held one; keystroke observers can't see that.
    pub(crate) key_held: bool,
    browsers: Result<Vec<EditorTarget>, UiError>,
    browsers_gen: u64,
    detecting_browsers: bool,
    _detect_browsers: Option<Task<()>>,
    _tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub struct AppearanceChanged;

impl gpui::EventEmitter<AppearanceChanged> for Navigation {}

impl Focusable for Navigation {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn list<T: Send + 'static>(
    topics: &'static [Topic],
    read: crate::query::Fetch<(), T>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<Navigation>,
) -> Entity<Query<(), T>> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Query::new((), topics, read, connection, io, cx))
}

fn needs_legacy_browser_lookup(saved: Option<&str>) -> bool {
    saved.is_some_and(|s| !s.is_empty() && !s.contains(['/', '\\']))
}

fn resolve_browser(saved: Option<String>, detected: &[EditorTarget]) -> Option<String> {
    saved.map(|saved| {
        editors::resolve_saved(detected, &saved)
            .and_then(|target| target.open_with.clone())
            .unwrap_or(saved)
    })
}

impl Navigation {
    pub fn new(
        services: crate::services::Services,
        workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
        sessions: Entity<Query<(), Vec<ActiveSession>>>,
        store: ClientState,
        updates: Entity<crate::update::Updates>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (connection, io) = (services.connection.clone(), services.io.clone());
        let omarchy_bar = {
            let cfg = connection.read(cx).config().omarchy_bar.clone();
            let io = io.clone();
            cx.new(|cx| crate::omarchy_bar::OmarchyBar::new(cfg, io, cx))
        };
        let hosts = crate::features::hosts::new(&connection, &io, cx);
        let kept_reads = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| crate::features::changes::KeptReads::new(connection, io, cx))
        };
        let state = store.get();
        let appearance = store.appearance();
        cx.set_global(effects::LinkBrowser(store.browser()));
        let settings_store = services.settings.clone();
        let quick_settings = {
            let (nav, connection, store, io) = (
                cx.weak_entity(),
                connection.clone(),
                settings_store.clone(),
                io.clone(),
            );
            cx.new(|cx| QuickSettings::new(nav, connection, store, io, cx))
        };
        let account = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| AccountButton::new(connection, io, cx))
        };
        let open_in = {
            let nav = cx.weak_entity();
            cx.new(|cx| OpenIn::new(nav, &connection, &io, cx))
        };
        let system = {
            let (nav, connection, io, store) = (
                cx.weak_entity(),
                connection.clone(),
                io.clone(),
                settings_store.clone(),
            );
            cx.new(|cx| System::new(nav, connection, io, store, window, cx))
        };
        let archived = list(
            &[Topic::Workstreams],
            fetch(|c: Arc<RpcClient>, ()| async move { c.list_archived_workstreams().await }),
            &connection,
            &io,
            cx,
        );
        // A project import changes the config (Bootstrap); its Lead lists before any session runs.
        // The Lead's harness is a setting, so a Settings change re-reads it.
        let leads = list(
            &[
                Topic::Workstreams,
                Topic::ActiveSessions,
                Topic::Bootstrap,
                Topic::Settings,
            ],
            fetch(|c: Arc<RpcClient>, ()| async move { c.list_leads().await }),
            &connection,
            &io,
            cx,
        );
        let focus = cx.focus_handle();
        let scripts = {
            let (dock, nav, focus) = (state.scripts.clone(), cx.weak_entity(), focus.clone());
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| Scripts::new(dock, nav, focus, connection, io, cx))
        };
        let ptys = services.ptys.clone();
        let sidebar = {
            let (nav, services, leads) = (cx.weak_entity(), services.clone(), leads.clone());
            cx.new(|cx| Sidebar::new(nav, services, leads, cx))
        };
        let sidebar_drawer = {
            let sidebar = sidebar.clone();
            cx.new(|_| SidebarDrawer::new(sidebar, crate::navigation::drawer::SIDEBAR_NARROW))
        };
        let lead_reviews = {
            let (services, leads) = (services.clone(), leads.clone());
            cx.new(|cx| LeadReviews::new(services, leads, cx))
        };
        let lead_dock = {
            let (nav, services, leads) = (cx.weak_entity(), services.clone(), leads.clone());
            let (scripts, reviews) = (scripts.clone(), lead_reviews.clone());
            cx.new(|cx| LeadDockView::new(nav, services, leads, scripts, reviews, window, cx))
        };
        let lead_threads = lead_dock.read(cx).threads.clone();
        let lead_overlay = {
            let dock = lead_dock.clone();
            cx.new(|cx| LeadDockOverlay::new(dock, cx))
        };
        let board = {
            let (nav, services, archived, leads) = (
                cx.weak_entity(),
                services.clone(),
                archived.clone(),
                leads.clone(),
            );
            let kept_reads = kept_reads.clone();
            cx.new(|cx| BoardView::new(nav, services, archived, leads, kept_reads, cx))
        };
        let session_controls = {
            let (nav, services, leads) = (cx.weak_entity(), services.clone(), leads.clone());
            cx.new(|cx| crate::features::statusbar::SessionControls::new(nav, services, leads, cx))
        };
        let server_status = {
            let (nav, services, hosts, leads) = (
                cx.weak_entity(),
                services.clone(),
                hosts.clone(),
                leads.clone(),
            );
            cx.new(|cx| {
                crate::features::statusbar::ServerStatus::new(nav, services, hosts, leads, cx)
            })
        };
        let server_popover = {
            let (nav, services, hosts, leads) = (
                cx.weak_entity(),
                services.clone(),
                hosts.clone(),
                leads.clone(),
            );
            cx.new(|cx| {
                crate::features::statusbar::ServerPopover::new(nav, services, hosts, leads, cx)
            })
        };
        let dashboard = dashboard::new(&connection, &io, &settings_store, &ptys, window, cx);
        let nav_entity = cx.entity();
        let subscriptions = vec![
            cx.observe(&nav_entity, |this, _, cx| {
                this.sync_sessions_follow(cx);
                if !this.in_practice(cx)
                    && let Route::Project { path, item: None } = &this.route
                {
                    let props = this.board_props(path);
                    this.board.update(cx, |b, cx| b.sync(props, cx));
                }
            }),
            // The board's cards fold them; also adopt missed PTY spawns on (re)connect.
            cx.observe(&ptys, |this, _, cx| {
                this.reconcile_spawned_ptys(cx);
                this.open_early_target(cx);
                cx.notify();
            }),
            // A title-bar popover joins the Escape order, as its registry entry does.
            cx.observe(&quick_settings, |this, _, cx| this.follow_popovers(cx)),
            cx.observe(&account, |this, _, cx| this.follow_popovers(cx)),
            cx.observe(&open_in, |this, _, cx| this.follow_popovers(cx)),
            cx.observe(&lead_reviews, |this, _, cx| {
                this.follow_popovers(cx);
                this.sidebar.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            cx.observe(&session_controls, |_, _, cx| cx.notify()),
            Self::watch_prompt_chords(cx),
            cx.observe(&scripts, |this, scripts, cx| {
                this.state.scripts = scripts.read(cx).dock.clone();
                this.save();
                cx.notify();
            }),
            cx.observe(&connection, |this, _, cx| {
                this.follow_connection(cx);
                this.open_early_target(cx);
            }),
            cx.subscribe(
                &connection,
                |this, _, _: &crate::connection::Focused, cx| {
                    this.omarchy_bar
                        .update(cx, |bar, cx| bar.retry_startup_if_needed(cx));
                },
            ),
            cx.observe(&services.bootstrap, |this, _, cx| {
                this.open_early_target(cx);
                cx.notify();
            }),
            cx.observe(&workstreams, |this, _, cx| {
                this.drop_gone_item(cx);
                this.open_early_target(cx);
                this.post_held(cx);
            }),
            cx.observe(&sessions, |this, _, cx| {
                this.take_lead_tabs(cx);
                this.adopt_session_titles(cx);
                this.reconcile_spawned_sessions(cx);
                this.open_early_target(cx);
                this.post_held(cx);
                cx.notify();
            }),
            cx.observe(&archived, |this, _, cx| {
                this.sync_critter_slots(cx);
                cx.notify();
            }),
            cx.observe(&leads, |this, _, cx| {
                this.take_lead_tabs(cx);
                this.leave_lead_page(cx);
                this.open_early_target(cx);
                cx.notify();
            }),
            cx.observe(&hosts, |this, hosts, cx| {
                let confirm = hosts.read(cx).confirm.clone();
                if matches!(confirm, Some(crate::features::hosts::Confirm::Switch(_))) {
                    this.pause_practice(cx);
                }
                this.status_open &= confirm.is_none();
                this.sync_server_stats_poll(cx);
                this.open_early_target(cx);
                cx.notify();
            }),
            cx.observe(&updates, |this, updates, cx| {
                this.store.save_updates(&updates.read(cx).memory);
            }),
            cx.subscribe(
                &updates,
                |this, updates, event: &crate::update::UpdateEvent, cx| {
                    let toast = crate::update::toast(event, &updates, cx.weak_entity(), cx);
                    this.show_toast(toast, cx);
                },
            ),
            cx.subscribe(&hosts, |this, _, event: &HostsEvent, cx| match event {
                HostsEvent::Toast { message, bad } => {
                    let tone = if *bad { Tone::Bad } else { Tone::Ok };
                    this.show_toast(Toast::new(message.clone(), tone), cx);
                }
            }),
            cx.observe(&services.settings, |this, store, cx| {
                this.post_held(cx);
                if let Some(s) = store.read(cx).view() {
                    rebind(&s.keybindings.overrides, cx);
                }
                cx.notify();
            }),
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| match notice {
                Notice::Connected => {
                    this.lost_at = None;
                    this._tick = None;
                    this.archiving.clear();
                    this.arm_spawned_reconcile(cx);
                    cx.notify();
                }
                Notice::Runtime(event) => {
                    this.follow_lead_note(event, cx);
                    this.follow_archiving(event, cx);
                    this.notify_runtime(event, cx);
                    this.follow_spawn(event, cx);
                    this.follow_pty_title(event, cx);
                    crate::features::terminal::follow_started(event, cx);
                }
                Notice::EventsMissed => {
                    // WHY: the end of an ask may be among them, and the next one must still post.
                    untell_all(cx);
                    this.archiving.clear();
                    this.arm_spawned_reconcile(cx);
                    cx.notify();
                }
                Notice::Lost => untell_all(cx),
            }),
            cx.observe_global::<crate::features::session::written::Written>(|_, cx| cx.notify()),
            cx.observe_global::<subagents::Expanded>(|this, cx| {
                this.state.expanded_drawers = cx.global::<subagents::Expanded>().0.clone();
                this.save();
            }),
            cx.observe_global::<tasks::Collapsed>(|this, cx| {
                this.state.tasks_collapsed = tasks::collapsed(cx);
                this.save();
                cx.notify();
            }),
        ];
        cx.set_global(tasks::Collapsed(state.tasks_collapsed));
        cx.set_global(subagents::Expanded(state.expanded_drawers.clone()));
        let nav = cx.weak_entity();
        cx.set_global(subagents::Sources {
            nav,
            connection: connection.clone(),
            io: services.io.clone(),
            sessions: sessions.clone(),
            ptys: ptys.clone(),
        });
        let nav = cx.weak_entity();
        cx.set_global(ShellServices {
            nav,
            connection: connection.clone(),
            io: io.clone(),
        });
        kinds::set_host(cx.entity_id(), cx);
        crate::features::files::register(cx);
        crate::features::library::register(cx);
        crate::features::review::register(cx);
        crate::seams::register_browse_folder(
            std::rc::Rc::new(crate::features::projects::browse::open),
            cx,
        );
        crate::features::session::cards::register_open_library_docs(
            std::rc::Rc::new(crate::features::workstreams::docs::open),
            cx,
        );
        let mut clicks = crate::notify::clicks();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let target = match clicks.recv().await {
                    Ok(target) => target,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let opened = this.update_in(cx, |this, window, cx| {
                    if this.dealt_with(&target, cx) {
                        return;
                    }
                    cx.activate(true);
                    window.activate_window();
                    this.open_target(target, cx);
                });
                if opened.is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut this = Self {
            connection,
            hosts,
            updates,
            io,
            services,
            workshop: None,
            workshop_sub: None,
            workstreams,
            sessions,
            archived,
            archive_work: Default::default(),
            leads,
            seeds: Seeds::default(),
            written: None,
            lead_dock,
            lead_overlay,
            scripts,
            merge_watch: None,
            changes: None,
            kept_reads,
            aside_resize_from: None,
            sidebar_resize_from: None,
            aside_view_chosen: false,
            plan_auto_opened: HashSet::new(),
            plan_seen_without: HashSet::new(),
            plan_aside: None,
            goal: None,
            goal_pick: None,
            goal_auto_opened: HashSet::new(),
            reviewing: None,
            review: None,
            drawer: None,
            drawer_at: 0,
            viewport: (f32::MAX, false, false),
            title_room: Default::default(),
            frame_sides: 0.0,
            page_scroll: gpui::ScrollHandle::new(),
            route: Route::Home,
            back: Vec::new(),
            lead_return: false,
            lead_past: None,
            state,
            store,
            appearance,
            os: hyprlayer_ui::theme::Mode::from_appearance(window.appearance()),
            omarchy: None,
            omarchy_bar,
            settings_view: None,
            library: Library::default(),
            project_settings_dialog: None,
            dashboard,
            quick_settings,
            account,
            open_in,
            lead_reviews,
            system,
            views: HashMap::new(),
            overlay: None,
            overlay_at: 0,
            popover: false,
            popover_at: 0,
            detail_popover_at: 0,
            tour_at: 0,
            layer_seq: 0,
            status_open: false,
            tab_scroll: HashMap::new(),
            zoom: None,
            pane_sizes: Default::default(),
            split_from: None,
            tab_pills: HashMap::new(),
            tab_glides: false,
            sidebar,
            sidebar_drawer,
            sidebar_carry: Carry::default(),
            panel_fold: None,
            panel_folds: 0,
            early_target: None,
            bar_target_wait_limit: std::time::Duration::from_secs(120),
            applying_target: false,
            switching_server: false,
            unposted: Default::default(),
            lead_threads,
            last_items: HashMap::new(),
            board,
            board_carry: Carry::default(),
            tab_activity_rev: 0,
            tabs_rev: 0,
            session_controls,
            server_status,
            server_popover,
            branch_copied: None,
            toast: None,
            lost_at: None,
            route_read: 0,
            archiving: Default::default(),
            stage_write: None,
            create_form: None,
            create_reads: HashMap::new(),
            rename_form: None,
            add_dialog: None,
            add_reads: None,
            remove_dialog: None,
            tour: None,
            setup_required: false,
            focus,
            shown: None,
            refocus: false,
            key_held: false,
            browsers: Ok(Vec::new()),
            browsers_gen: 0,
            detecting_browsers: false,
            _detect_browsers: None,
            _tick: None,
            _subscriptions: subscriptions,
        };
        this.init_library(window, cx);
        this.sync_server_stats_poll(cx);
        if needs_legacy_browser_lookup(this.store.browser().as_deref()) {
            this.refresh_browsers(cx);
        }
        this
    }

    /// Drops saved tabs whose kind has no registered `TabKind` (retired kinds or newer builds).
    pub fn drop_unknown_tabs(&mut self, cx: &App) {
        crate::tabs::tree::drop_unknown(&mut self.state.tabs, |kind| {
            kinds::is_registered(kind, cx)
        });
    }

    fn follow_connection(&mut self, cx: &mut Context<Self>) {
        self.status_open &= self.connection.read(cx).client().is_some();
        let lost = matches!(self.connection.read(cx).status(), Status::Lost { .. });
        if lost && self.lost_at.is_none() {
            self.lost_at = Some(Instant::now());
            let planned = {
                let h = self.hosts.read(cx);
                h.planned_restart || h.updating
            };
            // `showLost` replaces the toast, without its on-dismiss; the card takes its place.
            if !planned {
                self.toast = None;
            }
            // The bar's seconds count ticks while the link is down.
            self._tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
        cx.notify();
    }

    /// An item that is no longer an active workstream is cleared once the list is read.
    /// Archived workstreams' script docks, mounted views and session models go too.
    fn drop_gone_item(&mut self, cx: &mut Context<Self>) {
        // A read that started before a create can land without it; only a settled list counts.
        let query = self.workstreams.read(cx);
        let route_trusted = query.value_read() > self.route_read;
        let live: Option<HashSet<String>> = query
            .current(cx)
            .filter(|_| query.settled())
            .map(|list| list.iter().map(|w| w.item.id.clone()).collect());
        if let Some(live) = live {
            self.retain_live_workstreams(&live, route_trusted, cx);
            crate::features::changes::warm(self, cx);
        }
        self.sync_critter_slots(cx);
        self.leave_lead_page(cx);
        self.prune_archiving(cx);
        cx.notify();
    }

    pub(crate) fn sync_critter_slots(&mut self, cx: &App) {
        let ws_query = self.workstreams.read(cx);
        let Some(all) = ws_query.current(cx) else {
            return;
        };
        let ws_ok = ws_query.settled() && ws_query.error().is_none();
        let leads = self.leads.read(cx).last().map_or(&[][..], Vec::as_slice);
        let mut changed = crate::features::projects::assign_critter_slots(
            all,
            leads,
            &self.state.pins,
            &mut self.state.critter_slots,
        );
        let arch_query = self.archived.read(cx);
        if ws_ok
            && arch_query.settled()
            && arch_query.error().is_none()
            && let Some(archived) = arch_query.current(cx)
        {
            let known: HashSet<&str> = all
                .iter()
                .map(|w| w.item.id.as_str())
                .chain(archived.iter().map(|a| a.item.id.as_str()))
                .collect();
            let before = self.state.critter_slots.len();
            self.state
                .critter_slots
                .retain(|id, _| known.contains(id.as_str()));
            changed |= self.state.critter_slots.len() != before;
        }
        if changed {
            self.save();
        }
    }

    pub(crate) fn retain_live_workstreams(
        &mut self,
        live: &HashSet<String>,
        route_trusted: bool,
        cx: &mut Context<Self>,
    ) {
        if let Route::Project {
            item: Some(id),
            path,
        } = &self.route
        {
            // ...and for the route, only one read after it was set.
            if route_trusted && !live.contains(id) {
                let board = Route::project(path);
                self.set_route(board, cx);
            }
        }
        let keep =
            |ws: &str| live.contains(ws) || (!route_trusted && self.route.item() == Some(ws));
        let before_views = self.views.len();
        self.views.retain(|(ws, _), _| keep(ws));
        self.tab_pills.retain(|(ws, _), _| keep(ws));
        self.tab_scroll.retain(|(ws, _), _| keep(ws));
        if self.shown.as_ref().is_some_and(|(ws, _)| !keep(ws)) {
            self.shown = None;
        }
        if self.reviewing.as_deref().is_some_and(|ws| !keep(ws)) {
            self.reviewing = None;
        }
        let dropped_review = self
            .review
            .as_ref()
            .is_some_and(|r| !keep(r.read(cx).workstream_id()));
        if dropped_review {
            self.review = None;
        }
        if self
            .changes
            .as_ref()
            .is_some_and(|c| !keep(&c.read(cx).workstream))
        {
            self.changes = None;
        }
        self.kept_reads.update(cx, |kept, _| kept.retain(live));
        if self.views.len() != before_views || dropped_review {
            self.tabs_rev += 1;
            self.tab_activity_rev += 1;
            // Run after GPUI's effect flush drops the evicted views' SessionModels.
            cx.defer(crate::features::session::live::released);
        }
        self.scripts.update(cx, |s, _| s.retain(live));
        let live_plans: HashSet<String> =
            live.iter().filter_map(|id| self.carried_plan(id)).collect();
        self.board
            .update(cx, |b, _| b.retain_workstreams(live, &live_plans));
    }

    pub fn save(&mut self) {
        self.store.save(&self.state);
    }

    /// The one way the look changes, as `setMode` is in the webview: saved, then `Desktop` restyles.
    pub fn set_appearance(&mut self, change: impl FnOnce(&mut Appearance), cx: &mut Context<Self>) {
        let mut next = self.appearance.clone();
        change(&mut next);
        let next = next.normalized();
        if next == self.appearance {
            return;
        }
        self.appearance = next;
        self.store.save_appearance(&self.appearance);
        cx.emit(AppearanceChanged);
        cx.notify();
        // Cached views key on their bounds, not the rem size.
        cx.refresh_windows();
    }

    /// The window's size caps the zoom shown; nothing is saved, the chosen level stays.
    pub fn set_zoom_fits(&mut self, fits: u16, cx: &mut Context<Self>) {
        let shown = self.appearance.zoom_level();
        self.appearance.fits = fits;
        if self.appearance.zoom_level() != shown {
            cx.emit(AppearanceChanged);
            cx.refresh_windows();
        }
    }

    pub fn browsers(&self) -> Result<&[EditorTarget], &UiError> {
        self.browsers.as_deref()
    }

    pub fn detecting_browsers(&self) -> bool {
        self.detecting_browsers
    }

    pub fn refresh_browsers(&mut self, cx: &mut Context<Self>) {
        self.browsers_gen = self.browsers_gen.wrapping_add(1);
        let generation = self.browsers_gen;
        match &self.connection.read(cx).config().browsers {
            Editors::Fixed(list) => {
                self.browsers = Ok(list.clone());
                self.detecting_browsers = false;
                self._detect_browsers = None;
                self.sync_link_browser(cx);
                cx.notify();
            }
            Editors::Detect(registry) => {
                self.detecting_browsers = true;
                let registry = registry.clone();
                let found = self.io.spawn(async move {
                    tokio::task::spawn_blocking(move || editors::detect_browsers(&registry)).await
                });
                self._detect_browsers = Some(cx.spawn(async move |this, cx| {
                    let found = match found.await {
                        Ok(Ok(found)) => Ok(found),
                        failed => Err(UiError::from(AppError::internal(format!(
                            "browser detection failed: {failed:?}"
                        )))),
                    };
                    let _ = this.update(cx, |this, cx| {
                        if this.browsers_gen != generation {
                            return;
                        }
                        this.browsers = found;
                        this.detecting_browsers = false;
                        this.sync_link_browser(cx);
                        cx.notify();
                    });
                }));
            }
        }
    }

    pub fn browser(&self) -> Option<String> {
        resolve_browser(
            self.store.browser(),
            self.browsers.as_deref().unwrap_or_default(),
        )
    }

    /// `useBrowser.setBrowser`: saved, and links open there from now on.
    pub fn set_browser(&mut self, browser: Option<String>, cx: &mut Context<Self>) {
        self.store.save_browser(browser);
        self.sync_link_browser(cx);
        cx.notify();
    }

    fn sync_link_browser(&self, cx: &mut Context<Self>) {
        cx.set_global(effects::LinkBrowser(self.browser()));
    }

    pub fn toggles(&self) -> Toggles {
        self.store.toggles()
    }

    pub fn set_toggles(&mut self, change: impl FnOnce(&mut Toggles), cx: &mut Context<Self>) {
        let mut next = self.store.toggles();
        change(&mut next);
        self.store.save_toggles(next);
        self.sync_server_stats_poll(cx);
        cx.notify();
    }

    pub(crate) fn sync_server_stats_poll(&self, cx: &mut App) {
        let active = self.store.toggles().server_stats && !self.hosts.read(cx).updating;
        self.services
            .host_stats
            .update(cx, |h, cx| h.set_status_bar(active, cx));
    }

    fn settings_page(&mut self, cx: &mut Context<Self>) -> Entity<SettingsPage> {
        let store = &self.services.settings;
        self.settings_view
            .get_or_insert_with(|| {
                let (nav, store) = (cx.weak_entity(), store.clone());
                let (updates, hosts) = (self.updates.clone(), self.hosts.clone());
                cx.new(|cx| SettingsPage::new(nav, store, updates, hosts, cx))
            })
            .clone()
    }

    /// A sign-in card's "Open settings": its harness's tab, remembering the way back.
    pub fn begin_reauth(
        &mut self,
        session: String,
        harness: Option<HarnessTab>,
        cx: &mut Context<Self>,
    ) {
        if let Some(harness) = harness {
            let back = self.route.clone();
            let reauth = Reauth {
                session,
                harness,
                back,
            };
            self.settings_page(cx)
                .update(cx, |p, cx| p.begin_reauth(reauth, cx));
        }
        self.open_settings(Section::Harnesses, harness, cx);
    }

    pub fn forget_reauth(&mut self, session: &str, cx: &mut Context<Self>) {
        if let Some(page) = &self.settings_view {
            page.update(cx, |p, cx| p.forget_reauth(session, cx));
        }
    }

    /// Settings at `section`, and `harness`'s tab.
    pub fn open_settings(
        &mut self,
        section: Section,
        harness: Option<HarnessTab>,
        cx: &mut Context<Self>,
    ) {
        let page = self.settings_page(cx);
        page.update(cx, |p, cx| p.show(section, harness, cx));
        self.go(Route::Settings, cx);
    }

    pub fn open_settings_at_critters(&mut self, cx: &mut Context<Self>) {
        let page = self.settings_page(cx);
        page.update(cx, |p, cx| {
            p.show(Section::Appearance, None, cx);
            p.reveal_critters(cx);
        });
        self.go(Route::Settings, cx);
    }

    pub(crate) fn zoom(&mut self, step: Option<bool>, cx: &mut Context<Self>) {
        self.set_appearance(|a| a.zoom = step.map_or(0, |up| a.zoom_step(up)), cx);
    }

    pub fn workstream(&self, id: &str, cx: &App) -> Option<WorkstreamView> {
        self.workstreams
            .read(cx)
            .last()
            .and_then(|list| list.iter().find(|w| w.item.id == id).cloned())
    }

    pub fn projects<'a>(&self, cx: &'a App) -> Option<&'a [ProjectView]> {
        self.services.projects(cx)
    }

    pub fn app_settings(&self, cx: &App) -> Option<AppSettings> {
        self.services.app_settings(cx)
    }

    pub fn project(&self, path: &str, cx: &App) -> Option<ProjectView> {
        self.projects(cx)
            .and_then(|list| list.iter().find(|p| p.path == path).cloned())
    }

    pub fn project_name(&self, path: &str, cx: &App) -> String {
        crate::format::project_name(self.projects(cx).unwrap_or(&[]), path)
    }

    pub fn lead_for(&self, project: &str, cx: &App) -> Option<LeadView> {
        crate::features::lead::lead_for(&self.leads, project, cx)
    }

    pub fn lead_for_session(&self, session_id: &str, cx: &App) -> Option<LeadView> {
        let enabled = self
            .app_settings(cx)
            .and_then(|s| s.agent_control.lead)
            .is_some_and(|l| l.enabled);
        enabled
            .then(|| {
                self.leads.read(cx).last().and_then(|l| {
                    l.iter()
                        .find(|l| l.session_id.as_deref() == Some(session_id))
                        .cloned()
                })
            })
            .flatten()
    }

    // Routing

    /// Every route write, so each one sets `refocus`.
    fn set_route(&mut self, route: Route, cx: &mut Context<Self>) -> Route {
        self.refocus = true;
        self.lead_return = false;
        if let Some(id) = route.item().filter(|id| self.route.item() != Some(*id)) {
            self.route_read = self.workstreams.read(cx).fetches();
            // Only a read started from here on can say the item is gone.
            if self.workstream(id, cx).is_none() {
                self.workstreams.update(cx, |q, cx| q.invalidate(cx));
            }
        }
        if let Route::Project { path, item } = &route {
            self.last_items.insert(path.clone(), item.clone());
        }
        let previous = std::mem::replace(&mut self.route, route);
        self.sync_sessions_follow(cx);
        crate::features::changes::warm(self, cx);
        if let Some(page) = &self.workshop {
            let visible = self.route == Route::Workshop;
            page.update(cx, |p, cx| p.set_visible(visible, cx));
        }
        if self.route == Route::Library {
            self.poke_library(cx);
        }
        if self.route == Route::Settings
            && previous != Route::Settings
            && self
                .settings_view
                .as_ref()
                .is_none_or(|p| p.read(cx).section == Section::General)
        {
            self.refresh_browsers(cx);
        }
        previous
    }

    fn sync_sessions_follow(&self, cx: &mut Context<Self>) {
        let ws = self.scripts_workstream(cx);
        // WHY: a pick in the sessions list changes the route while that list updates.
        cx.defer(move |cx| session_extras::sessions::follow(ws.as_deref(), cx));
    }

    pub(crate) fn in_practice(&self, cx: &App) -> bool {
        self.tour
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|t| t.read(cx).practice_board().is_some())
    }

    pub(crate) fn pause_practice(&mut self, cx: &mut Context<Self>) {
        if let Some(tour) = self.tour.as_ref().and_then(WeakEntity::upgrade)
            && tour.read(cx).practice_board().is_some()
        {
            tour.update(cx, |t, cx| t.pause_in(self, cx));
        }
    }

    pub(crate) fn close_for_practice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_overlay(None);
        self.set_drawer(None);
        self.close_popovers(window, cx);
        cx.notify();
    }

    pub fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        let lead = route.item().filter(|ws| self.is_lead_workstream(ws, cx));
        match lead.map(str::to_string) {
            Some(ws) => self.show_lead(&ws, None, cx),
            None => self.go_page(route, cx),
        }
    }

    pub(crate) fn go_page(&mut self, route: Route, cx: &mut Context<Self>) {
        self.pause_practice(cx);
        if route == self.route || self.hold_leave(Leave::Go(route.clone()), cx) {
            return;
        }
        self.go_now(route, cx);
    }

    /// `go` past the Library's unsaved-changes prompt.
    pub(crate) fn go_now(&mut self, route: Route, cx: &mut Context<Self>) {
        self.pause_practice(cx);
        if route == self.route {
            return;
        }
        self.cancel_pending_bar_target();
        if route == Route::Library {
            self.arrive_library(None, cx);
        }
        let previous = self.set_route(route, cx);
        self.back.push(previous);
        self.set_overlay(None);
        self.reviewing = None;
        let kept = self.drawer.filter(|d| self.route.shows_drawer(*d));
        self.set_drawer(kept);
        self.board.update(cx, |b, cx| {
            b.close_picker(cx);
            b.close_detail_popover(cx);
        });
        self.status_open = false;
        self.follow_project(cx);
        cx.notify();
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        let leaving = self.back.last().is_some_and(|r| *r != Route::Library);
        if leaving && self.hold_leave(Leave::Back, cx) {
            return;
        }
        self.back_now(cx);
    }

    pub(crate) fn back_now(&mut self, cx: &mut Context<Self>) {
        if let Some(mut route) = self.back.pop() {
            self.cancel_pending_bar_target();
            if let Some(ws) = (route.item())
                .filter(|ws| self.is_lead_workstream(ws, cx) && !self.holds_ordinary_tab(ws, cx))
                .map(str::to_string)
            {
                let depth = self.back.len();
                self.show_lead(&ws, None, cx);
                self.back.truncate(depth);
                return;
            }
            // A workstream archived since shows its board instead.
            if let Route::Project {
                path,
                item: Some(id),
            } = &route
                && self.workstream(id, cx).is_none()
            {
                route = Route::project(path);
            }
            self.set_route(route, cx);
            let kept = self.drawer.filter(|d| self.route.shows_drawer(*d));
            self.set_drawer(kept);
            self.follow_project(cx);
            cx.notify();
        }
    }

    pub fn refresh_omarchy_bar(&mut self, cx: &mut Context<Self>) {
        self.omarchy_bar.update(cx, |bar, cx| bar.refresh(cx));
    }

    pub fn open_workstream(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(w) = self.workstream(id, cx) {
            self.go(Route::workstream(&w.item.project_path, id), cx);
        }
    }

    pub(crate) fn look(&self) -> crate::appearance::Look {
        crate::appearance::look(
            self.appearance.theme,
            self.appearance.volt_tone,
            self.appearance.critters,
            self.os,
            self.omarchy.as_ref(),
        )
    }

    pub(crate) fn critter_set(&self) -> hyprlayer_ui::critter::Set {
        self.look().critters
    }

    pub(crate) fn sidebar_props(&self, cx: &App) -> SidebarProps {
        SidebarProps {
            route: self.route.clone(),
            sidebar_width: self
                .sidebar_width()
                .or(self.panel_fold.filter(|f| !f.opening).map(|f| f.width)),
            compact: self.compact(),
            drawer_open: self.drawer == Some(Drawer::Project),
            sidebar_collapsed: self.state.sidebar_collapsed,
            setup_required: self.setup_required,
            practice: self.in_practice(cx),
            pins: self.state.pins.clone(),
            critter_slots: self.state.critter_slots.clone(),
            critter_set: self.critter_set(),
            reduce_motion: cx.reduce_motion(),
            collapsed_parents: self.state.collapsed_parents.clone(),
            archiving: self.archiving.clone(),
            tab_activity_rev: self.tab_activity_rev,
            tabs_rev: self.tabs_rev,
            thoughts: self.library.status_sync.clone(),
        }
    }

    fn render_sidebar_slot(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.sync_critter_slots(cx);
        let props = self.sidebar_props(cx);
        let total_w = RAIL_W + props.sidebar_width.unwrap_or(0.0);
        let handle = props
            .sidebar_width
            .filter(|_| !self.narrow() && !props.practice)
            .map(|w| self.sidebar_handle(w, cx));
        self.sidebar.update(cx, |s, cx| s.sync(props, cx));
        let sidebar = self.sidebar.clone();
        let body: Vec<gpui::AnyElement> = if Anchors::active(cx) {
            vec![
                div()
                    .w(zpx(total_w))
                    .h_full()
                    .flex_none()
                    .child(sidebar)
                    .into_any_element(),
            ]
        } else {
            let renders = sidebar.clone();
            self.sidebar_carry
                .around(
                    AnyView::from(sidebar),
                    StyleRefinement::default()
                        .w(zpx(total_w))
                        .h_full()
                        .flex_none(),
                    move |cx| renders.read(cx).renders(),
                )
                .into_iter()
                .collect()
        };
        let slot = div().relative().flex_none().h_full().flex().children(body);
        match self.panel_fold {
            Some(fold) => drawer::folding(slot, fold),
            None => slot.children(handle).into_any_element(),
        }
    }

    pub(crate) fn lead_dock_props(&self) -> LeadDockProps {
        LeadDockProps {
            project: self
                .route
                .project_path()
                .filter(|_| self.route.item().is_none())
                .map(str::to_string),
            lead_panel_hidden: self.state.lead_panel_hidden,
            lead_state: self.state.lead.clone(),
            past: (self.lead_past.clone()).filter(|p| self.route == Route::project(&p.project)),
        }
    }

    /// The lead queue follows the shown project, as `useLeadQueue(projectPath)` does.
    fn follow_project(&mut self, cx: &mut Context<Self>) {
        self.remember_project(cx);
        self.pause_library_sync(cx);
        self.sync_thoughts_status(cx);
        let nav = cx.entity();
        cx.defer(move |cx| {
            let (sidebar, props) = {
                let n = nav.read(cx);
                (n.sidebar.clone(), n.sidebar_props(cx))
            };
            sidebar.update(cx, |s, cx| s.sync(props, cx));
        });
        let active_scripts = self.scripts_workstream(cx);
        self.scripts
            .update(cx, |s, cx| s.sync_visibility(active_scripts.as_deref(), cx));
        let project = self.route.project_path().map(str::to_string);
        let dock_props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| {
            d.follow_project(project.as_deref(), cx);
            d.sync(dock_props, cx);
        });
        let on_board = self.route.project_path().is_some() && self.route.item().is_none();
        if on_board {
            let board_props = self.board_props(project.as_deref().unwrap_or_default());
            self.board.update(cx, |b, cx| b.sync(board_props, cx));
        } else {
            self.board
                .update(cx, |b, _| b.leave_board(project.as_deref()));
        }
    }

    /// A terminal tab's PTY agent, if the tab runs one; a plain shell has none.
    pub(crate) fn tab_pty_agent(&self, workstream: &str, tab: &Tab, cx: &App) -> Option<PtyAgent> {
        self.pty_agent(workstream, seed::running(&tab.spec)?, cx)
    }

    /// A PTY agent of the shown workstream, from the shared `Services::ptys` read.
    pub(crate) fn pty_agent(&self, workstream: &str, terminal: &str, cx: &App) -> Option<PtyAgent> {
        let listed = self.services.ptys.read(cx).last()?;
        listed
            .iter()
            .find(|a| a.workstream_id == workstream && a.terminal_id == terminal)
            .cloned()
    }

    // Tabs

    /// The shown workstream's tabs, seeded on first sight as `seedWorkstreamTabs` does.
    pub fn tabs(&mut self, workstream: &str) -> &mut WsTabs {
        self.state.tabs.entry(workstream.to_string()).or_default()
    }

    fn tabs_to_open(&mut self, workstream: &str, cx: &App) -> &mut WsTabs {
        if !self.is_lead_workstream(workstream, cx) {
            return self.tabs(workstream);
        }
        // WHY: a saved workstream with no tabs loads with a default agent.
        let bare =
            self.route.item() != Some(workstream) && !self.holds_ordinary_tab(workstream, cx);
        let tabs = (self.state.tabs.entry(workstream.to_string())).or_insert_with(WsTabs::blank);
        let defaults = (tabs.tabs.iter())
            .filter(|t| bare && !is_lead_title(&t.spec) && t.spec.key.is_none())
            .map(|t| t.id)
            .collect::<Vec<_>>();
        for id in defaults {
            tabs.close_even_last(id);
        }
        tabs
    }

    pub fn tab_spec(&self, workstream: &str, tab: u32) -> Option<&TabSpec> {
        match tab {
            LEAD_CHAT => self.state.lead_chats.get(workstream),
            id => (self.state.tabs.get(workstream)?.tabs.iter())
                .find(|t| t.id == id)
                .map(|t| &t.spec),
        }
    }

    fn tab_spec_mut(&mut self, workstream: &str, tab: u32) -> Option<&mut TabSpec> {
        match tab {
            LEAD_CHAT => self.state.lead_chats.get_mut(workstream),
            id => (self.state.tabs.get_mut(workstream)?.tabs.iter_mut())
                .find(|t| t.id == id)
                .map(|t| &mut t.spec),
        }
    }

    pub fn current_tabs(&self) -> Option<(&str, &WsTabs)> {
        let id = self.route.item()?;
        Some((id, self.state.tabs.get(id)?))
    }

    /// `isSessionVisible`'s tab half: the workstream is shown and the tab is a pane's active one.
    pub fn shows(&self, workstream: &str, tab: u32, cx: &App) -> bool {
        if matches!(tab, LEAD_CHAT | PAST_LEAD) {
            return (tab == PAST_LEAD) == self.lead_past.is_some()
                && self.shows_lead(workstream, cx)
                && !self.lead_covered(cx);
        }
        self.route.item() == Some(workstream)
            && self
                .state
                .tabs
                .get(workstream)
                .is_some_and(|t| t.active.values().any(|id| *id == tab))
    }

    fn with_tabs(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut WsTabs, &mut Vec<Tab>) -> bool,
    ) -> bool {
        let Some(id) = self.route.item().map(str::to_string) else {
            return false;
        };
        if self.workstream(&id, cx).is_none() {
            return false;
        }
        let mut closed = Vec::new();
        let changed = f(self.tabs(&id), &mut closed);
        for tab in closed {
            self.drop_view(&id, tab, cx);
        }
        if changed {
            self.tabs_rev += 1;
            self.prune_tab_scroll(&id);
            self.save();
            cx.notify();
            self.leave_empty_page(&id, cx);
        }
        changed
    }

    fn leave_lead_page(&mut self, cx: &mut Context<Self>) {
        let lead = (self.route.item())
            .filter(|ws| self.is_lead_workstream(ws, cx))
            .filter(|ws| self.state.tabs.get(*ws).is_none_or(|t| t.tabs.is_empty()))
            .map(str::to_string);
        if let Some(ws) = lead {
            self.back.retain(|r| r.item() != Some(ws.as_str()));
            self.show_lead(&ws, None, cx);
            self.back.retain(|r| r.item() != Some(ws.as_str()));
        }
    }

    fn leave_empty_page(&mut self, workstream: &str, cx: &mut Context<Self>) {
        let empty = (self.state.tabs.get(workstream)).is_none_or(|t| t.tabs.is_empty());
        let Some(project) = (self.route.project_path())
            .filter(|_| empty && self.route.item() == Some(workstream))
            .filter(|_| self.is_lead_workstream(workstream, cx))
            .map(str::to_string)
        else {
            return;
        };
        self.back.retain(|r| r.item() != Some(workstream));
        self.set_route(Route::project(&project), cx);
        self.follow_project(cx);
        cx.notify();
    }

    /// Pane ids are reused, so a gone pane's scroller must not outlive it.
    fn prune_tab_scroll(&mut self, workstream: &str) {
        if let Some(tabs) = self.state.tabs.get(workstream) {
            (self.tab_scroll).retain(|(ws, pane), _| ws != workstream || tabs.layout.holds(*pane));
        }
    }

    fn drop_view(&mut self, workstream: &str, tab: Tab, cx: &mut Context<Self>) {
        if let Some(running) = seed::running(&tab.spec) {
            let dismissed = &mut self.tabs(workstream).dismissed;
            if !dismissed.iter().any(|id| id == running) {
                dismissed.push(running.to_string());
            }
            // `AGENT_TABS_SEEN_CAP`.
            let over = dismissed.len().saturating_sub(200);
            dismissed.drain(..over);
        }
        let archived = self
            .state
            .tabs
            .get(workstream)
            .is_some_and(|t| t.archived.iter().any(|a| a.id == tab.id));
        // A restored tab never shown has no view, yet still runs, so its kind always hears.
        let view = self.views.remove(&(workstream.to_string(), tab.id));
        self.tab_pills.remove(&(workstream.to_string(), tab.id));
        self.tabs_rev += 1;
        self.tab_activity_rev += 1;
        let project = self
            .workstream(workstream, cx)
            .map(|w| w.item.project_path)
            .unwrap_or_default();
        if let Some(kind) = kinds::get(&tab.spec.kind, cx) {
            let place = TabPlace {
                workstream: workstream.to_string(),
                project,
                tab: tab.id,
                spec: tab.spec,
            };
            kind.close(&place, view.as_ref(), archived, cx);
        }
    }

    /// Focuses the tab showing `session`, or opens one, as `selectAgentTab` does.
    pub fn select_agent_tab(
        &mut self,
        workstream: &str,
        session: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let spec = TabSpec {
            origin: self.session_origin(session, cx),
            ..TabSpec::keyed(crate::tabs::tree::SESSION, session, title)
        };
        self.open_chat(workstream, spec, cx);
    }

    pub(crate) fn open_chat(&mut self, workstream: &str, spec: TabSpec, cx: &mut Context<Self>) {
        if self.is_lead_chat(workstream, &spec, cx) {
            return self.show_lead(workstream, spec.key.as_deref(), cx);
        }
        self.tabs_to_open(workstream, cx).open(spec);
        self.tabs_rev += 1;
        self.save();
        if self.is_lead_workstream(workstream, cx) {
            self.go_tabs(workstream, cx);
        }
        cx.notify();
    }

    pub(crate) fn forget_view(&mut self, workstream: &str, tab: u32) {
        let key = (workstream.to_string(), tab);
        self.views.remove(&key);
        self.tab_pills.remove(&key);
    }

    pub(crate) fn show_tab(&mut self, workstream: &str, tab: u32, cx: &mut Context<Self>) {
        self.cancel_pending_bar_target();
        self.tabs(workstream).focus_tab(tab);
        self.tabs_rev += 1;
        self.save();
        self.go_tabs(workstream, cx);
        cx.notify();
    }

    fn go_tabs(&mut self, workstream: &str, cx: &mut Context<Self>) {
        if let Some(project) = self.workstream(workstream, cx).map(|w| w.item.project_path) {
            self.go_page(Route::workstream(&project, workstream), cx);
        }
    }

    /// A listed session's origin, which its tab keeps so closing it never ends another desktop's.
    pub(crate) fn session_origin(&self, session: &str, cx: &App) -> Option<SessionOrigin> {
        let listed = self.sessions.read(cx).last()?;
        let row = listed.iter().find(|a| a.session.id == session)?;
        Some(row.session.origin)
    }

    /// Focuses the tab `spec` keys, else opens it, and shows that workstream's page.
    pub fn reveal_tab(&mut self, workstream: &str, spec: TabSpec, cx: &mut Context<Self>) {
        if self.workstream(workstream, cx).is_none() {
            return;
        }
        if self.is_lead_chat(workstream, &spec, cx) {
            return self.show_lead(workstream, spec.key.as_deref(), cx);
        }
        self.tabs_to_open(workstream, cx).open(spec);
        self.tabs_rev += 1;
        self.go_tabs(workstream, cx);
        self.save();
        cx.notify();
    }

    /// Appends `spec` to `workstream`'s focused pane and shows that workstream's page.
    pub fn open_tab(
        &mut self,
        workstream: &str,
        spec: TabSpec,
        cx: &mut Context<Self>,
    ) -> Option<u32> {
        self.workstream(workstream, cx)?;
        let tab = self.tabs_to_open(workstream, cx).append(spec);
        self.tabs_rev += 1;
        self.go_tabs(workstream, cx);
        self.save();
        cx.notify();
        Some(tab)
    }

    /// A tab's view if one was built, without building it.
    pub fn built_view(&self, workstream: &str, tab: u32) -> Option<AnyView> {
        self.views.get(&(workstream.to_string(), tab)).cloned()
    }

    /// Open tabs' views in (workstream, tab id) order.
    pub fn tab_views(&self) -> Vec<&AnyView> {
        let mut views: Vec<_> = self.views.iter().collect();
        views.sort_by(|a, b| a.0.cmp(b.0));
        views.into_iter().map(|(_, view)| view).collect()
    }

    /// The shown workstream's focused tab's view, once it has rendered.
    pub fn active_view(&self) -> Option<AnyView> {
        let (workstream, tabs) = self.current_tabs()?;
        let tab = tabs.active_tab()?;
        self.views.get(&(workstream.to_string(), tab.id)).cloned()
    }

    /// An unstarted agent tab's mode, which its own composer holds, for its pill's badge.
    pub(crate) fn tab_stage(
        &self,
        workstream: &str,
        tab: &Tab,
        cx: &App,
    ) -> Option<hyprlayer_models::Stage> {
        (self.views.get(&(workstream.to_string(), tab.id)))
            .and_then(SessionTab::of)
            .and_then(|tab| tab.read(cx).composer(cx))
            .map(|composer| composer.read(cx).stage())
    }

    /// An agent tab's state and streaming, for its dot; a tab never opened has only the row's.
    pub(crate) fn tab_session(
        &self,
        workstream: &str,
        tab: &Tab,
        cx: &App,
    ) -> Option<(SessionState, bool)> {
        let id = tab.spec.key.as_deref()?;
        let open = (self.views.get(&(workstream.to_string(), tab.id)))
            .and_then(SessionTab::of)
            .and_then(|tab| tab.read(cx).model().cloned())
            .and_then(|model| {
                model
                    .read(cx)
                    .entry()
                    .map(|e| (e.view.state, e.view.streaming))
            });
        open.or_else(|| {
            let listed = self.sessions.read(cx).last()?;
            let row = listed.iter().find(|a| a.session.id == id)?;
            Some((row.session.state, false))
        })
    }

    /// Moves keyboard focus to the focused pane's shown tab when it changes, or to the shell, since
    /// a hidden view keeps focus otherwise.
    pub fn follow_focus(
        &mut self,
        workstream: &str,
        tab: Option<&Tab>,
        view: Option<&AnyView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = tab.map(|tab| (workstream.to_string(), tab.id));
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        let took = tab.zip(view).is_some_and(|(tab, view)| {
            kinds::get(&tab.spec.kind, cx).is_some_and(|kind| kind.focus(view, window, cx))
        });
        if !took {
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
    }

    fn apply_tab_changes(&mut self, cx: &mut Context<Self>) {
        let changes = kinds::take_changes(cx);
        if changes.is_empty() {
            return;
        }
        let engine = self.new_tab_engine(cx);
        // A session's title can list before its tab is bound to it.
        let bound = changes
            .iter()
            .any(|(_, c)| matches!(c, Change::Update(u) if u.key.is_some()));
        for (place, change) in changes {
            let ws = place.workstream.as_str();
            let closed = match change {
                Change::Update(update) => {
                    let taken = update.key.clone();
                    if let Some(spec) = self.tab_spec_mut(ws, place.tab) {
                        spec.update(update);
                    }
                    taken.and_then(|key| self.close_double(&place, &key, cx))
                }
                Change::Open(spec) if self.is_lead_workstream(ws, cx) => {
                    let (nav, ws) = (cx.entity(), ws.to_string());
                    // WHY: this runs in the shell's render, which can't change the route.
                    cx.defer(move |cx| nav.update(cx, |n, cx| n.reveal_tab(&ws, spec, cx)));
                    None
                }
                Change::Open(spec) => {
                    if let Some(tabs) = self.state.tabs.get_mut(ws) {
                        tabs.open(spec);
                    }
                    None
                }
                Change::Unbind => {
                    if let Some(spec) = self.tab_spec_mut(ws, place.tab) {
                        spec.unbind();
                    }
                    None
                }
                Change::Show(LEAD_CHAT | PAST_LEAD) => {
                    let (nav, ws) = (cx.entity(), ws.to_string());
                    // WHY: this runs in the shell's render, which can't update the panel.
                    cx.defer(move |cx| nav.update(cx, |n, cx| n.show_lead(&ws, None, cx)));
                    None
                }
                Change::Show(tab) => {
                    if let Some(tabs) = self.state.tabs.get_mut(ws) {
                        tabs.focus_tab(tab);
                    }
                    None
                }
                Change::Redraft(redraft) => {
                    self.redraft(ws, redraft, cx);
                    None
                }
                Change::DetachDoc(path) => {
                    if let Some(spec) = self.tab_spec_mut(ws, place.tab) {
                        spec.detach_doc(&path);
                    }
                    None
                }
                Change::AttachDoc(doc) => {
                    if let Some(spec) = self.tab_spec_mut(ws, place.tab) {
                        spec.attach_doc(doc);
                    }
                    None
                }
                Change::DropDocs(role) => {
                    if let Some(spec) = self.tab_spec_mut(ws, place.tab) {
                        spec.drop_role(role);
                    }
                    None
                }
                Change::Close if self.is_lead_workstream(ws, cx) => {
                    let (nav, ws) = (cx.entity(), ws.to_string());
                    cx.defer(move |cx| nav.update(cx, |n, cx| n.leave_empty_page(&ws, cx)));
                    (self.state.tabs.get_mut(&place.workstream))
                        .and_then(|t| t.close_even_last(place.tab))
                }
                Change::Close => self.state.tabs.get_mut(ws).and_then(|tabs| {
                    // `close` keeps the last tab, so a view closing itself leaves a fresh one.
                    if tabs.tabs.len() == 1 && tabs.tabs[0].id == place.tab {
                        let title = tabs.new_agent_title();
                        tabs.append(seed::agent(engine.as_deref(), title));
                    }
                    tabs.close(place.tab)
                }),
            };
            if let Some(tab) = closed {
                self.drop_view(&place.workstream, tab, cx);
                self.prune_tab_scroll(&place.workstream);
            }
        }
        self.tabs_rev += 1;
        if bound {
            self.adopt_session_titles(cx);
        }
        self.save();
    }

    fn redraft(&self, ws: &str, redraft: Redraft, cx: &mut Context<Self>) {
        let tab = (self.state.tabs.get(ws))
            .and_then(|tabs| tabs.tabs.iter().find(|t| t.id == redraft.tab))
            .filter(|t| t.spec.kind == crate::tabs::tree::SESSION)
            .map(|t| (t.spec.key.clone()).unwrap_or_else(|| drafts::tab(ws, t.id)));
        let lead = (redraft.tab == LEAD_CHAT).then(|| drafts::tab(ws, LEAD_CHAT));
        let Some(draft) = tab.or(redraft.session).or(lead) else {
            return;
        };
        let key = drafts::key(&self.connection.read(cx).target().name(), &draft);
        let saved = cx.global::<SavedDrafts>().0.clone();
        // WHY: this runs in the shell's render, which can't update the composer.
        cx.defer(move |cx| {
            saved.update(cx, |d, cx| d.replace(&key, &redraft.was, &redraft.text, cx))
        });
    }

    fn close_double(&mut self, place: &TabPlace, key: &str, cx: &App) -> Option<Tab> {
        let tabs = self.state.tabs.get_mut(&place.workstream)?;
        let kind = &tabs.tabs.iter().find(|t| t.id == place.tab)?.spec.kind;
        let double = tabs.tabs.iter().find(|t| {
            t.id != place.tab && t.spec.kind == *kind && t.spec.key.as_deref() == Some(key)
        })?;
        let (id, kind) = (double.id, kind.clone());
        let dirty = self
            .views
            .get(&(place.workstream.clone(), id))
            .zip(kinds::get(&kind, cx))
            .is_some_and(|(view, k)| k.dirty(view, cx));
        if dirty {
            if let Some(tab) = tabs.tabs.iter_mut().find(|t| t.id == id) {
                tab.spec.key = None;
            }
            return None;
        }
        tabs.close(id).map(|mut tab| {
            // WHY: `close` ends the session its tab names, and this tab still shows it.
            tab.spec.key.take_if(|_| kind == crate::tabs::tree::SESSION);
            tab
        })
    }

    pub fn tab_view(
        &mut self,
        workstream: &str,
        tab: &Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyView {
        let key = (workstream.to_string(), tab.id);
        if let Some(view) = self.views.get(&key) {
            return view.clone();
        }
        let project = self
            .workstream(workstream, cx)
            .map(|w| w.item.project_path)
            .unwrap_or_default();
        let place = TabPlace {
            workstream: workstream.to_string(),
            project,
            tab: tab.id,
            spec: tab.spec.clone(),
        };
        let view = kinds::open(&place, window, cx);
        // The shell paints the pill, and notifies per chunk and keystroke, so only a change may.
        if let Some(session) = SessionTab::of(&view) {
            let at = key.clone();
            cx.observe(&session, move |this, session, cx| {
                let tab = session.read(cx);
                let model = tab.model();
                let entry = model.and_then(|m| m.read(cx).entry());
                let pill = Pill {
                    model: model.map(Entity::entity_id),
                    dot: entry.map(|e| {
                        (
                            e.view.state,
                            e.view.streaming,
                            dashboard::fleet::classify(e, None),
                        )
                    }),
                    ask: entry.and_then(|e| {
                        dashboard::fleet::entry_ask(e, &|id| crate::services::agent_title(id, cx))
                    }),
                    stage: tab.composer(cx).map(|c| c.read(cx).stage()),
                };
                let prev = this.tab_pills.get(&at);
                if prev != Some(&pill) {
                    if prev.map(|p| p.model) != Some(pill.model) {
                        this.tabs_rev += 1;
                    }
                    this.tab_pills.insert(at.clone(), pill);
                    this.tab_activity_rev += 1;
                    cx.notify();
                }
            })
            .detach();
        }
        if let Ok(terminal) = view.clone().downcast::<TerminalView>() {
            cx.subscribe(&terminal, |this, _, _: &Detected, cx| {
                this.tab_activity_rev += 1;
                cx.notify();
            })
            .detach();
            cx.subscribe(&terminal, |this, _, _: &Lifecycle, cx| {
                this.tab_activity_rev += 1;
                cx.notify();
            })
            .detach();
            let (ws, tab) = key.clone();
            cx.subscribe(&terminal, move |this, _, _: &RestartAsked, cx| {
                let controls = (this.state.tabs.get(&ws))
                    .and_then(|tabs| tabs.tabs.iter().find(|t| t.id == tab))
                    .and_then(|t| {
                        crate::features::session_extras::pty::tab_controls(this, &ws, t, cx)
                    });
                if let Some(f) = controls {
                    crate::features::session_extras::pty::restart(&f, cx);
                }
            })
            .detach();
        }
        self.views.insert(key, view.clone());
        self.tabs_rev += 1;
        self.tab_activity_rev += 1;
        view
    }

    /// The tab's open view shows its process ended.
    pub(crate) fn tab_exited(&self, workstream: &str, tab: u32, cx: &App) -> bool {
        (self.views.get(&(workstream.to_string(), tab)))
            .and_then(|v| v.clone().downcast::<TerminalView>().ok())
            .is_some_and(|v| v.read(cx).exited().is_some())
    }

    /// An unhooked agent tab's state, as its open view reads it from the output.
    pub(crate) fn tab_detected(&self, workstream: &str, tab: u32, cx: &App) -> Option<AgentState> {
        (self.views.get(&(workstream.to_string(), tab)))
            .and_then(|v| v.clone().downcast::<TerminalView>().ok())
            .and_then(|v| v.read(cx).detected())
    }

    // Async calls

    /// Runs `call` on the io thread with the live client, then `done` on the foreground.
    pub fn rpc<T, Fut>(
        &mut self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        self.services.call_in(call, done, window, cx);
    }

    /// What a feature's own entity reads and calls the server through.
    pub fn services(&self) -> crate::services::Services {
        self.services.clone()
    }

    pub fn fail(&mut self, error: &UiError, cx: &mut Context<Self>) {
        log::warn!("{}: {}", error.code, error.message);
        let toast = Toast::new(error.message.clone(), Tone::Bad);
        let toast = match &error.remedy {
            Some(remedy) => toast.body(remedy.clone()),
            None => toast,
        };
        self.show_toast(toast, cx);
    }

    pub fn note(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show_toast(Toast::new(message, Tone::Ok), cx);
    }

    pub fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::features::review::shown(self) {
            keys::spend(cx);
        }
        self.set_overlay(None);
        self.board.update(cx, |b, cx| {
            b.close_picker(cx);
            b.close_detail_popover(cx);
        });
        self.status_open = false;
        session_extras::sessions::close(cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn close_popovers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status_open = false;
        self.board.update(cx, |b, cx| {
            b.close_picker(cx);
            b.close_detail_popover(cx);
        });
        session_extras::sessions::close(cx);
        self.session_controls.update(cx, |c, cx| c.close(cx));
        if let Some(watch) = &self.goal {
            watch.chip.update(cx, |c, cx| c.close(cx));
        }
        self.quick_settings
            .update(cx, |q, cx| q.dismiss(window, cx));
        self.account.update(cx, |a, cx| a.dismiss(window, cx));
        self.open_in.update(cx, |o, cx| o.dismiss(window, cx));
        (self.lead_reviews).update(cx, |r, cx| r.dismiss(window, cx));
    }

    pub(crate) fn active_session_tab(&self) -> Option<Entity<SessionTab>> {
        self.active_view().and_then(|v| SessionTab::of(&v))
    }

    fn scopes(&self, cx: &App) -> String {
        if self.in_practice(cx) {
            return "Practice".to_string();
        }
        let mut scopes = vec![When::Always.context()];
        if let Route::Project { item, .. } = &self.route {
            scopes.push(When::Project.context());
            if item.is_some() {
                scopes.push(When::Workstream.context());
            }
        }
        if self.active_session_tab().is_some() {
            scopes.push(When::Session.context());
        }
        scopes.join(" ")
    }

    // Commands

    fn on_search(&mut self, _: &SearchOpen, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Some(Overlay::Search(_))) {
            self.close_overlay(window, cx);
            return;
        }
        let nav = cx.entity().downgrade();
        let palette = cx.new(|cx| SearchPalette::new(nav, window, cx));
        self.close_popovers(window, cx);
        self.set_overlay(Some(Overlay::Search(palette)));
        cx.notify();
    }

    pub fn open_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_practice(cx) {
            return;
        }
        let nav = cx.entity().downgrade();
        let panel = cx.new(|cx| ArchivePanel::new(nav, window, cx));
        self.archive_work.clear_purged();
        self.close_popovers(window, cx);
        self.set_overlay(Some(Overlay::Archive(panel)));
        // The list re-reads only when the sweep changed something.
        self.refresh_archive(window, cx);
        cx.notify();
    }

    pub(crate) fn tab_command(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut WsTabs) -> bool,
    ) {
        self.with_tabs(cx, |tabs, _| f(tabs));
    }

    fn on_new_tab(&mut self, _: &TabNew, _: &mut Window, cx: &mut Context<Self>) {
        let engine = self.new_tab_engine(cx);
        self.tab_command(cx, |t| {
            let title = t.new_agent_title();
            t.append(seed::agent(engine.as_deref(), title));
            true
        });
    }

    fn on_archive_tab(&mut self, _: &TabArchive, window: &mut Window, cx: &mut Context<Self>) {
        if crate::features::review::shown(self) {
            return crate::features::review::close(self, cx);
        }
        self.archive_active_tab(window, cx);
    }

    /// Archives the focused tab, asking first while its agent works.
    pub fn archive_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self
            .current_tabs()
            .and_then(|(_, t)| t.active_tab())
            .cloned()
        else {
            return;
        };
        let working = self.active_view().is_some_and(|view| {
            kinds::get(&tab.spec.kind, cx).is_some_and(|kind| kind.working(&view, cx))
        });
        if working {
            self.stop_agent_dialog(tab.id, tab.spec.title, window, cx);
        } else {
            self.archive_tab(tab.id, cx);
        }
    }

    /// `closePane`: the pane goes and each tab ends unless it detaches (`endOrDetach`); no confirm.
    pub(crate) fn close_pane(&mut self, pane: u32, cx: &mut Context<Self>) {
        self.with_tabs(cx, |t, closed| match t.close_pane(pane) {
            Some(tabs) => {
                closed.extend(tabs);
                true
            }
            None => false,
        });
    }

    pub fn archive_tab(&mut self, id: u32, cx: &mut Context<Self>) {
        let lone = self.leaves_with_last(cx);
        self.with_tabs(cx, |t, closed| {
            let Some(tab) = t.tabs.iter().find(|tab| tab.id == id) else {
                return false;
            };
            // Viewer and terminal tabs close; only agent tabs are kept to reopen.
            let agent = tab.spec.kind == crate::tabs::tree::SESSION;
            let taken = match agent {
                true if lone => t.archive_even_last(id),
                true => t.archive(id),
                false if lone => t.close_even_last(id),
                false => t.close(id),
            };
            closed.extend(taken.clone());
            taken.is_some()
        });
    }

    pub(crate) fn leaves_with_last(&self, cx: &App) -> bool {
        (self.route.item()).is_some_and(|ws| self.is_lead_workstream(ws, cx))
    }

    fn on_close_tab(&mut self, _: &TabClose, _: &mut Window, cx: &mut Context<Self>) {
        if crate::features::review::shown(self) {
            return;
        }
        let lone = self.leaves_with_last(cx);
        self.with_tabs(cx, |t, closed| {
            let Some(id) = t.active_tab().map(|tab| tab.id) else {
                return false;
            };
            let taken = match lone {
                true => t.close_even_last(id),
                false => t.close(id),
            };
            closed.extend(taken.clone());
            taken.is_some()
        });
    }

    pub(crate) fn on_split(&mut self, dir: Dir, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.current_tabs().map(|(_, t)| t.focused);
        if !focused.is_some_and(|pane| self.can_split(pane, dir, window)) {
            return;
        }
        let engine = self.new_tab_engine(cx);
        self.tab_command(cx, |t| {
            let title = t.new_agent_title();
            t.split(dir, seed::agent(engine.as_deref(), title));
            true
        });
    }

    fn on_focus_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let shown = self.current_tabs().map(|(ws, _)| ws.to_string());
        if shown.is_some_and(|ws| self.zoomed(&ws).is_some()) {
            return;
        }
        self.tab_command(cx, |t| t.focus_side(side));
    }

    fn on_cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !crate::features::review::shown(self) {
            self.tab_command(cx, |t| t.cycle(forward));
        }
    }

    fn on_select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.tab_command(cx, |t| t.select(index));
    }

    fn on_cycle_stage(&mut self, _: &WsCycleStage, window: &mut Window, cx: &mut Context<Self>) {
        if crate::features::review::shown(self) {
            return cx.propagate();
        }
        // Only an agent tab with no session yet picks its stage.
        let fresh = self
            .current_tabs()
            .and_then(|(_, t)| t.active_tab())
            .is_some_and(|tab| {
                tab.spec.kind == crate::tabs::tree::SESSION && tab.spec.key.is_none()
            });
        match self.route.item().map(str::to_string).filter(|_| fresh) {
            Some(id) => self.cycle_stage(&id, window, cx),
            None => cx.propagate(),
        }
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &ToggleProjectSidebar,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_project_sidebar(cx);
    }

    fn on_toggle_lead_panel(
        &mut self,
        _: &ToggleLeadPanel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_lead_panel_hidden(!self.state.lead_panel_hidden, cx);
    }

    pub(crate) fn set_lead_panel_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        self.state.lead_panel_hidden = hidden;
        self.save();
        let dock_props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| d.sync(dock_props, cx));
        cx.notify();
    }

    /// The Lead's chat lives in the board's dock. On the board the shortcut toggles it; from
    /// elsewhere in the project it brings the board up expanded, and its next press goes back.
    fn on_lead_open(&mut self, _: &LeadOpen, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || self.system.read(cx).quitting()
            || self.overlay.is_some()
            || self.tour_intro_open(cx)
        {
            return;
        }
        let Some(path) = self.route.project_path().map(str::to_string) else {
            return;
        };
        let Some(lead) = self.lead_for(&path, cx) else {
            return;
        };
        let started = lead.session_id.is_some();
        let expanded = matches!(
            self.lead_dock.read(cx).phase(),
            DockPhase::Open | DockPhase::Growing
        );
        let shown = expanded && self.route.item().is_none();
        if !started && !shown && !self.keeps_lead_draft(&path, cx) {
            return self.focus_lead_ask(&path, window, cx);
        }
        match (self.route.item(), std::mem::take(&mut self.lead_return)) {
            (None, true) if expanded => {
                self.lead_go(DockEvent::Minimize, window, cx);
                self.go_back(cx);
            }
            (None, _) if expanded => self.lead_go(DockEvent::Minimize, window, cx),
            (None, _) => self.open_lead_chat(window, cx),
            (Some(_), _) => {
                let Some(ws) = lead.workstream_id else {
                    return;
                };
                if self.state.lead_panel_hidden {
                    self.set_lead_panel_hidden(false, cx);
                }
                self.show_lead(&ws, None, cx);
                self.lead_return = self.route.item().is_none();
            }
        }
    }

    fn focus_lead_ask(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.lead_return = false;
        if self.state.lead.expanded.contains(path) {
            self.fold_lead(path, cx);
        }
        self.close_popovers(window, cx);
        self.status_open = false;
        self.board.update(cx, |b, cx| {
            b.close_picker(cx);
            b.close_detail_popover(cx);
        });
        if self.drawer.is_some() {
            self.set_drawer(None);
        }
        let board = Route::project(path);
        self.go_page(board.clone(), cx);
        // WHY: the shell takes the keyboard after a route change, and here the ask box takes it.
        self.refocus &= self.route != board;
        if self.route != board {
            return;
        }
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| {
            d.sync(props, cx);
            d.focus_ask(path, window, cx);
        });
        cx.notify();
    }

    pub(crate) fn open_lead_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.lead_panel_hidden {
            self.set_lead_panel_hidden(false, cx);
        }
        self.read_past_lead(None, cx);
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| {
            d.sync(props, cx);
            d.open_chat(window, cx);
        });
    }

    pub fn set_drawer(&mut self, drawer: Option<Drawer>) {
        if self.drawer.is_none() && drawer.is_some() {
            self.layer_seq += 1;
            self.drawer_at = self.layer_seq;
        }
        self.drawer = drawer;
    }

    /// Every write to `overlay`, stamping it when it opens.
    pub fn set_overlay(&mut self, overlay: Option<Overlay>) {
        if self.overlay.is_none() && overlay.is_some() {
            self.layer_seq += 1;
            self.overlay_at = self.layer_seq;
        }
        self.overlay = overlay;
    }

    pub(crate) fn note_detail_popover_opened(&mut self, cx: &App) {
        self.follow_popovers(cx);
        self.layer_seq += 1;
        self.detail_popover_at = self.layer_seq;
    }

    pub(crate) fn note_tour_opened(&mut self, cx: &App) {
        self.follow_popovers(cx);
        self.layer_seq += 1;
        self.tour_at = self.layer_seq;
    }

    fn tour_active(&self, cx: &App) -> bool {
        self.tour
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|t| t.read(cx).active_step(self, cx))
    }

    fn tour_intro_open(&self, cx: &App) -> bool {
        self.tour
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|t| t.read(cx).intro_step())
    }

    pub(crate) fn tour_is_topmost(&mut self, cx: &App) -> bool {
        self.follow_popovers(cx);
        let detail = self.board.read(cx).has_detail_popover();
        let practice = self.in_practice(cx);
        self.newest_layer(detail, true, practice) == Some(Layer::Tour)
    }

    pub(crate) fn detail_popover_is_topmost(&mut self, cx: &App) -> bool {
        self.follow_popovers(cx);
        let tour = self.tour_active(cx);
        let practice = self.in_practice(cx);
        self.newest_layer(true, tour, practice) == Some(Layer::DetailPopover)
    }

    fn newest_layer(&self, detail_open: bool, tour_open: bool, practice: bool) -> Option<Layer> {
        [
            (!practice && self.drawer.is_some()).then_some((self.drawer_at, Layer::Drawer)),
            (!practice && self.overlay.is_some()).then_some((self.overlay_at, Layer::Overlay)),
            (!practice && self.popover).then_some((self.popover_at, Layer::Popover)),
            detail_open.then_some((self.detail_popover_at, Layer::DetailPopover)),
            tour_open.then_some((self.tour_at, Layer::Tour)),
        ]
        .into_iter()
        .flatten()
        .max_by_key(|(at, _)| *at)
        .map(|(_, layer)| layer)
    }

    /// Stamps the Escape order when a title-bar popover opens. They open from their own triggers,
    /// so the shell hears of it by observing them rather than at a call site.
    fn follow_popovers(&mut self, cx: &App) {
        let open = self.quick_settings.read(cx).shown(cx)
            || self.account.read(cx).shown(cx)
            || self.open_in.read(cx).shown()
            || self.lead_reviews.read(cx).shown();
        if open && !self.popover {
            self.layer_seq += 1;
            self.popover_at = self.layer_seq;
        }
        self.popover = open;
    }

    pub(crate) fn layered(&mut self, cx: &App) -> bool {
        self.follow_popovers(cx);
        let detail = self.board.read(cx).has_detail_popover();
        let practice = self.in_practice(cx);
        self.newest_layer(detail, practice, practice).is_some()
    }

    pub(crate) fn layered_for_escape(&mut self, cx: &App) -> bool {
        self.follow_popovers(cx);
        let detail = self.board.read(cx).has_detail_popover();
        let tour = self.tour_active(cx);
        let practice = self.in_practice(cx);
        self.newest_layer(detail, tour, practice).is_some()
    }

    /// `useEscape`: the layer opened last closes first, so an overlay raised over a drawer takes
    /// Escape and the drawer stays.
    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.read(cx).is_dragging() {
            self.board.update(cx, |b, cx| b.cancel_drag(cx));
            return;
        }
        if crate::features::review::shown(self) && !keys::once(cx) {
            return;
        }
        // A popover closed from inside its own render notifies nothing, so re-read before judging.
        self.follow_popovers(cx);
        let detail = self.board.read(cx).has_detail_popover();
        let tour = self.tour_active(cx);
        let practice = self.in_practice(cx);
        match self.newest_layer(detail, tour, practice) {
            Some(Layer::DetailPopover) => {
                self.board.update(cx, |b, cx| b.close_detail_popover(cx));
                return;
            }
            Some(Layer::Drawer) => {
                self.set_drawer(None);
                return cx.notify();
            }
            Some(Layer::Popover) => {
                self.quick_settings
                    .update(cx, |q, cx| q.dismiss(window, cx));
                self.account.update(cx, |a, cx| a.dismiss(window, cx));
                self.open_in.update(cx, |o, cx| o.dismiss(window, cx));
                (self.lead_reviews).update(cx, |r, cx| r.dismiss(window, cx));
                self.follow_popovers(cx);
                return cx.notify();
            }
            _ => {}
        }
        if practice {
            return;
        }
        if let Some(page) = &self.library.page {
            page.update(cx, |p, cx| p.close(cx));
        }
        if let Some(page) = &self.workshop {
            page.update(cx, |p, cx| p.dismiss(cx));
        }
        let on_board = matches!(self.route, Route::Project { item: None, .. });
        let lead_open = matches!(
            self.lead_dock.read(cx).phase(),
            DockPhase::Open | DockPhase::Growing
        );
        if self.overlay.is_none() && on_board && lead_open {
            return self.lead_go(DockEvent::Minimize, window, cx);
        }
        // Settings is a page you step into, so Escape steps back out, as its breadcrumb does.
        if self.overlay.is_none() && self.route == Route::Settings {
            return if self.back.is_empty() {
                self.go(Route::Home, cx)
            } else {
                self.go_back(cx)
            };
        }
        self.close_overlay(window, cx);
    }

    pub fn dump(&self, cx: &App) -> Value {
        let tabs = self.current_tabs().map(|(ws, t)| {
            let panes: Vec<Value> = t
                .layout
                .leaves()
                .into_iter()
                .map(|pane| {
                    json!({
                        "id": pane,
                        "active": t.active_in(pane).map(|tab| tab.id),
                        "tabs": t.in_pane(pane).iter().map(|tab| json!({
                            "id": tab.id,
                            "title": tab.spec.title,
                            "kind": tab.spec.kind,
                            "key": tab.spec.key,
                            "origin": tab.spec.origin.map(hyprlayer_models::SessionOrigin::as_str),
                            "dot": crate::tabs::view::tab_dot_paint(self, ws, tab, cx)
                                .map(|(tone, pulse)| json!({ "tone": tone.name(), "pulse": pulse })),
                            "view": self.views.get(&(ws.to_string(), tab.id)).and_then(|v| {
                                kinds::get(&tab.spec.kind, cx).map(|k| k.dump(v, cx))
                            }),
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            // Pixels, so kept apart from `panes`, which guards record.
            let strips: Vec<Value> = (t.layout.leaves().into_iter())
                .map(|pane| {
                    let h = self.tab_scroll.get(&(ws.to_string(), pane)).map(|s| &s.handle);
                    let active = t.active_in(pane).map(|tab| tab.id);
                    let at = t.in_pane(pane).iter().position(|tab| Some(tab.id) == active);
                    // Whether the active pill lies wholly inside the strip's viewport.
                    let shown = h.zip(at).and_then(|(h, at)| {
                        let (item, view, x) = (h.bounds_for_item(at)?, h.bounds(), h.offset().x);
                        Some(item.left() + x >= view.left() - gpui::px(0.5) && item.right() + x <= view.right() + gpui::px(0.5))
                    });
                    json!({
                        "pane": pane,
                        "x": h.map(|h| f32::from(h.offset().x)),
                        "max": h.map(|h| f32::from(h.max_offset().x)),
                        "width": h.map(|h| f32::from(h.bounds().size.width)),
                        "activeShown": shown,
                    })
                })
                .collect();
            json!({
                "workstream": ws,
                "focused": t.focused,
                "panes": panes,
                "strips": strips,
                "archived": t.archived.iter().map(|a| a.id).collect::<Vec<_>>(),
            })
        });
        json!({
            "route": self.route_dump(cx),
            "back": self.back.len(),
            "sidebarCollapsed": self.state.sidebar_collapsed,
            "drawer": self.drawer.map(Drawer::name),
            "narrow": self.narrow(),
            "compact": self.compact(),
            "pins": self.state.pins,
            // What each sidebar row's dot shows, for the rows that show more than idle.
            "rowActivity": self.workstreams.read(cx).current(cx).map(|list| {
                list.iter()
                    .filter_map(|w| self.row_activity(&w.item.id, cx).map(|a| (w.item.id.clone(), a)))
                    .collect::<std::collections::BTreeMap<_, _>>()
            }),
            "tabs": tabs,
            "workstream": self.route.item().and_then(|id| self.workstream(id, cx)).map(|w| json!({
                "id": w.item.id,
                "title": w.item.title,
                "stage": w.item.stage.as_str(),
            })),
            "overlay": match &self.overlay {
                Some(Overlay::Search(p)) => p.read(cx).dump(cx),
                Some(Overlay::Archive(p)) => p.read(cx).dump(self, cx),
                Some(Overlay::Prompts(p, _)) => p.read(cx).dump(cx),
                None => Value::Null,
            },
            "board": self.board_dump(cx),
            "dashboard": (self.route == Route::Home).then(|| self.dashboard.read(cx).dump(cx)),
            "settings": self.settings_view.as_ref().map(|p| p.read(cx).dump(cx)),
            // Where Commit and Ship run, as the settings this client holds pick it.
            "actionEngine": (self.services.settings.read(cx).view())
                .and_then(|s| crate::features::terminal::action_engine(&s, hyprlayer_models::Stage::Commit)),
            "library": self.library_dump(cx),
            "projectSettings": self.project_settings_dialog.as_ref().and_then(WeakEntity::upgrade).map(|p| p.read(cx).dump(cx)),
            "quickSettings": self.quick_settings.read(cx).dump(cx),
            "account": self.account.read(cx).dump(cx),
            "openIn": self.open_in.read(cx).dump(cx),
            "system": self.system.read(cx).dump(),
            "lead": self.lead_dump(cx),
            "leadReviews": self.lead_reviews.read(cx).dump(self.lead_reading(cx).as_deref(), cx),
            "changes": self.changes.as_ref().map(|c| c.read(cx).dump(cx)),
            "aside": crate::features::changes::dump(self, cx),
            "liveSessions": crate::features::session::live::ids(cx),
            "review": crate::features::review::shown(self)
                .then(|| self.review.as_ref().map(|r| r.read(cx).dump(cx)))
                .flatten(),
            "status": self.status_dump(cx),
            "serverStats": self.server_status.read(cx).dump(self, cx),
            "scripts": self.scripts.read(cx).dump(self.scripts_workstream(cx).as_deref(), cx),
            "controls": self.controls_dump(cx),
            "toast": self.toast.as_ref().map(toast::Shown::dump),
            "workshop": self.workshop.as_ref().map(|p| p.read(cx).dump(cx)),
            "prompts": crate::features::prompts::run::dump(cx),
            "createWorkstream": self.create_form.as_ref().and_then(WeakEntity::upgrade).map(|f| f.read(cx).dump(cx)),
            "renameWorkstream": self.rename_form.as_ref().and_then(WeakEntity::upgrade).map(|f| f.read(cx).dump(cx)),
            "archiving": self.archiving,
            "archived": self.archived.read(cx).current(cx).map(|list| {
                list.iter().map(|a| a.item.id.clone()).collect::<Vec<_>>()
            }),
            "addProject": self.add_dialog.as_ref().and_then(WeakEntity::upgrade).map(|a| a.read(cx).dump(cx)),
            "removeProject": self.remove_dialog.as_ref().and_then(WeakEntity::upgrade).map(|r| r.read(cx).dump()),
        })
    }
}

impl Navigation {
    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(practice) = self
            .tour
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|t| t.read(cx).practice_board())
        {
            return self.render_practice_board(practice, cx);
        }
        self.board.update(cx, |b, cx| b.set_practice(None, cx));
        match self.route.clone() {
            Route::Home => self.dashboard.clone().into_any_element(),
            Route::Library => self.render_library(),
            Route::Settings => self.settings_page(cx).into_any_element(),
            Route::Project { path, item: None } => self.render_board(&path, window, cx),
            Route::Project { item: Some(id), .. } => self.render_workstream(&id, window, cx),
            Route::Workshop => self.workshop_page(cx).into_any_element(),
        }
    }
}

impl Navigation {
    /// Workstreams whose worktree the app owns, as `worktreeCount` counts them.
    pub fn worktree_count(
        workstreams: &Entity<Query<(), Vec<WorkstreamView>>>,
        cx: &App,
    ) -> Option<usize> {
        workstreams
            .read(cx)
            .current(cx)
            .map(|list| list.iter().filter(|w| w.item.app_owns_worktree()).count())
    }
}

impl Render for Navigation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_viewport(window);
        self.apply_tab_changes(cx);
        self.follow_goal(cx);
        // After this frame paints, so a shown tab starts at its own fit.
        if crate::features::terminal::launches_pending(cx) {
            let nav = cx.entity();
            window.defer(cx, move |window, cx| {
                nav.update(cx, |n, cx| n.launch_unseen(window, cx))
            });
        }
        // Held while a dialog is up: closing it restores the focus it took, maybe the hidden field.
        let refocus = self.refocus && self.overlay.is_none() && !window.has_active_dialog(cx);
        if refocus {
            self.refocus = false;
            // The shown tab takes focus back as it paints, after the shell's (defers run in order).
            self.shown = None;
        }
        let reviewing = crate::features::review::shown(self);
        let stray = reviewing && self.overlay.is_none() && self.focus.is_focused(window);
        if refocus || stray || window.focused(cx).is_none() {
            let nav = cx.entity();
            window.defer(cx, move |window, cx| {
                let focus = crate::features::review::focus(nav.read(cx), cx)
                    .unwrap_or_else(|| nav.read(cx).focus.clone());
                if !focus.is_focused(window) {
                    focus.focus(window, cx);
                }
                let chat = refocus && !nav.read(cx).in_practice(cx);
                if chat && nav.read(cx).lead_main_workstream(cx).is_some() {
                    let dock = nav.read(cx).lead_dock.clone();
                    dock.update(cx, |d, cx| d.focus_chat(window, cx));
                }
            });
        }
        let practice = self.in_practice(cx);
        let t = tokens(cx);
        let page = self.render_page(window, cx).into_any_element();
        let overlay = (!practice)
            .then(|| match &self.overlay {
                Some(Overlay::Search(p)) => Some(p.clone().into_any_element()),
                Some(Overlay::Prompts(p, _)) => Some(p.clone().into_any_element()),
                Some(Overlay::Archive(_)) | None => None,
            })
            .flatten();
        div()
            .id("shell")
            .key_context(self.scopes(cx).as_str())
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, _| {
                this.key_held = e.is_held;
            }))
            .capture_key_up(|e, _, cx| keys::released(e, cx))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.surface)
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(Some(true), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(Some(false), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(None, cx)))
            .on_action(cx.listener(Self::on_dismiss))
            .when(!practice, |el| {
                el.on_action(cx.listener(Self::on_search))
                    .on_action(cx.listener(Self::on_prompts))
                    .on_action(
                        cx.listener(|this, _: &NavDashboard, _, cx| this.go(Route::Home, cx)),
                    )
                    .on_action(cx.listener(|this, _: &NavLibrary, _, cx| {
                        let to = if this.route == Route::Library {
                            Route::Home
                        } else {
                            Route::Library
                        };
                        this.go(to, cx)
                    }))
                    .on_action(cx.listener(|this, _: &NavSettings, window, cx| {
                        this.quick_settings.update(cx, |q, cx| q.toggle(window, cx))
                    }))
                    .on_action(cx.listener(|this, _: &OpenSettingsPage, _, cx| {
                        this.open_settings(Section::General, None, cx)
                    }))
                    .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                        this.quick_settings.update(cx, |q, cx| q.open(window, cx))
                    }))
                    .on_action(cx.listener(|this, _: &NavBack, _, cx| this.go_back(cx)))
                    .on_action(cx.listener(Self::on_toggle_sidebar))
                    .on_action(cx.listener(Self::on_toggle_lead_panel))
                    .on_action(cx.listener(Self::on_lead_open))
                    .on_action(cx.listener(|this, _: &ProjectOpen, window, cx| {
                        this.add_project(AddMode::Disk, None, window, cx)
                    }))
                    .on_action(
                        cx.listener(|this, _: &WsNew, window, cx| this.new_workstream(window, cx)),
                    )
                    // WHY: the popover holds focus, so a drawer opened over it must capture Escape first.
                    .capture_action(cx.listener(|this, _: &Dismiss, _, cx| {
                        this.follow_popovers(cx);
                        if !this.popover {
                            return;
                        }
                        let detail = this.board.read(cx).has_detail_popover();
                        let tour = this.tour_active(cx);
                        match this.newest_layer(detail, tour, false) {
                            Some(Layer::DetailPopover) => {
                                this.board.update(cx, |b, cx| b.close_detail_popover(cx));
                                cx.stop_propagation();
                            }
                            Some(Layer::Drawer) => {
                                this.set_drawer(None);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::Escape, _, cx| {
                            if crate::features::review::shown(this) && keys::repeating(cx) {
                                return cx.stop_propagation();
                            }
                            this.follow_popovers(cx);
                            let detail = this.board.read(cx).has_detail_popover();
                            let tour = this.tour_active(cx);
                            match this.newest_layer(detail, tour, false) {
                                Some(Layer::DetailPopover) => {
                                    this.board.update(cx, |b, cx| b.close_detail_popover(cx));
                                    cx.stop_propagation();
                                }
                                Some(Layer::Drawer) => {
                                    this.set_drawer(None);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                _ => {}
                            }
                        },
                    ))
                    .on_action(cx.listener(|this, _: &WsCommit, window, cx| {
                        crate::features::changes::commit(this, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &WsShip, window, cx| {
                        crate::features::changes::ship(this, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ToggleChangesSidebar, window, cx| {
                        crate::features::changes::toggle(this, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ToggleMarkdownPreview, _, cx| {
                        crate::features::files::toggle_preview(this, cx)
                    }))
            })
            .when(!practice && self.route == Route::Library, |el| {
                el.on_action(
                    cx.listener(|this, _: &DocNew, window, cx| this.on_doc_new(window, cx)),
                )
            })
            .when(!practice && self.route.project_path().is_some(), |el| {
                el.on_action(
                    cx.listener(|this, _: &NavProjectDocs, _, cx| this.open_project_docs(cx)),
                )
                .on_action(cx.listener(Self::on_new_tab))
                .on_action(cx.listener(Self::on_archive_tab))
                .on_action(cx.listener(Self::on_close_tab))
                .on_action(cx.listener(|this, _: &TabReopen, _, cx| {
                    this.tab_command(cx, |t| t.reopen().is_some())
                }))
                .on_action(
                    cx.listener(|this, _: &TabToggleSplit, w, cx| this.on_split(Dir::Row, w, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &PaneSplitDown, w, cx| this.on_split(Dir::Col, w, cx)),
                )
                .on_action(cx.listener(|this, _: &PaneClose, _, cx| {
                    this.tab_command(cx, |t| {
                        let pane = t.focused;
                        t.layout.leaves().len() > 1 && t.merge_pane(pane)
                    })
                }))
                .on_action(
                    cx.listener(|this, _: &PaneFocusLeft, _, cx| {
                        this.on_focus_side(Side::Left, cx)
                    }),
                )
                .on_action(cx.listener(|this, _: &PaneFocusRight, _, cx| {
                    this.on_focus_side(Side::Right, cx)
                }))
                .on_action(
                    cx.listener(|this, _: &PaneFocusUp, _, cx| this.on_focus_side(Side::Up, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &PaneFocusDown, _, cx| {
                        this.on_focus_side(Side::Down, cx)
                    }),
                )
                .on_action(cx.listener(|this, _: &TabNext, _, cx| this.on_cycle_tab(true, cx)))
                .on_action(cx.listener(|this, _: &TabPrev, _, cx| this.on_cycle_tab(false, cx)))
                .on_action(cx.listener(|this, _: &TabSelect1, _, cx| this.on_select(0, cx)))
                .on_action(cx.listener(|this, _: &TabSelect2, _, cx| this.on_select(1, cx)))
                .on_action(cx.listener(|this, _: &TabSelect3, _, cx| this.on_select(2, cx)))
                .on_action(cx.listener(|this, _: &TabSelect4, _, cx| this.on_select(3, cx)))
                .on_action(cx.listener(|this, _: &TabSelect5, _, cx| this.on_select(4, cx)))
                .on_action(cx.listener(|this, _: &TabSelect6, _, cx| this.on_select(5, cx)))
                .on_action(cx.listener(|this, _: &TabSelect7, _, cx| this.on_select(6, cx)))
                .on_action(cx.listener(|this, _: &TabSelect8, _, cx| this.on_select(7, cx)))
                .on_action(cx.listener(|this, _: &TabSelectLast, _, cx| {
                    this.tab_command(cx, |t| t.select_last())
                }))
                .on_action(cx.listener(Self::on_cycle_stage))
                .on_action(cx.listener(Self::on_terminal_open))
                .on_action(|_: &ToggleArchivedAgents, window, cx| {
                    session_extras::sessions::toggle_archived(window, cx)
                })
                .on_action(cx.listener(Self::on_scripts_run))
                .on_action(cx.listener(Self::on_dock_full_height))
                .on_action(
                    cx.listener(|this, _: &TerminalZoomIn, _, cx| {
                        this.on_terminal_zoom(Some(1), cx)
                    }),
                )
                .on_action(cx.listener(|this, _: &TerminalZoomOut, _, cx| {
                    this.on_terminal_zoom(Some(-1), cx)
                }))
                .on_action(
                    cx.listener(|this, _: &TerminalZoomReset, _, cx| {
                        this.on_terminal_zoom(None, cx)
                    }),
                )
                .on_action(cx.listener(|this, _: &WsReview, _, cx| {
                    if keys::once(cx) {
                        crate::features::review::toggle(this, cx)
                    }
                }))
                .on_action(cx.listener(|this, _: &SessionStop, _, cx| {
                    if let Some(tab) = this.active_session_tab() {
                        tab.update(cx, |t, cx| t.stop_active(cx));
                    }
                }))
                .on_action(cx.listener(|this, _: &SessionClear, window, cx| {
                    let reviewing = crate::features::review::shown(this);
                    if let Some(tab) = this.active_session_tab().filter(|_| !reviewing) {
                        tab.update(cx, |t, cx| t.clear_active(window, cx));
                    }
                }))
                // `historyNext` registers only while a walk runs, and then works wherever focus is.
                .on_action(cx.listener(|this, _: &SessionHistoryNext, window, cx| {
                    let reviewing = crate::features::review::shown(this);
                    let walking = (this.active_session_tab().filter(|_| !reviewing))
                        .and_then(|tab| tab.read(cx).composer(cx))
                        .filter(|c| c.read(cx).walking());
                    match walking {
                        Some(composer) => composer.update(cx, |c, cx| c.history_next(window, cx)),
                        None => cx.propagate(),
                    }
                }))
                .on_action(cx.listener(|this, _: &SessionTogglePlan, _, cx| {
                    if this.lead_main_workstream(cx).is_none() {
                        tasks::toggle(cx);
                    }
                }))
            })
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .id("shell-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .on_drag_move(cx.listener(Self::drag_sidebar))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|nav, _, _, _| nav.end_pane_drag()),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|nav, _, _, _| nav.end_pane_drag()),
                    )
                    .child(self.render_sidebar_slot(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .bg(t.panel)
                            .border_t_1()
                            .border_color(t.edge)
                            .when(self.sidebar_width().is_none(), |el| {
                                el.border_l_1()
                                    .rounded_tl(zpx(crate::features::projects::BOX_RADIUS))
                            })
                            .child(self.render_outlet(page, window, cx))
                            .child(self.render_status_bar(window, cx)),
                    )
                    .children(self.render_drawers(window, cx)),
            )
            // Above every layer, as `<Toast />` is last in Root.tsx.
            .children(
                (!practice)
                    .then(|| self.render_review_card(window, cx))
                    .flatten(),
            )
            .children(
                self.render_toast(cx)
                    .map(|toast| deferred(toast).with_priority(hyprlayer_ui::popover::TOAST_LAYER)),
            )
            .child(self.system.clone())
            .when_some(overlay, |el, overlay| {
                el.child(
                    deferred(tracked(
                        "overlay",
                        // Modal: a press outside the panel closes it and reaches nothing below.
                        div()
                            .id("overlay")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .key_context("Overlay")
                            .child(overlay),
                    ))
                    .with_priority(OVERLAY_LAYER),
                )
            })
    }
}
