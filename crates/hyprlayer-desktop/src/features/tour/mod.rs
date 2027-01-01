pub mod place;
pub mod practice;
pub mod release_notes;
mod selection;
pub mod steps;
mod store;
mod task;
mod view;

use std::path::Path;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, Pixels, Size, Subscription,
    Task, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
use hyprlayer_models::Session;
use hyprlayer_ui::track::AnchorRect;
use serde_json::{Value, json};

use crate::appearance::CritterChoice;
use crate::connection::{Connection, Status as Link};
use crate::features::board::Column;
use crate::features::projects::settings::ProjectSettings;
use crate::io::Io;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use crate::query::Query;
use hyprlayer_ui::critter;
use practice::PracticeBoard;
use release_notes::{Release, ReleaseNotesStore};
use selection::{owes_first_run, path_steps, starts_owed_first_run};
use steps::{Anchor, Need, RINGS_FEATURE, RINGS_STEP_ID, Reveal, Signal, Step, TourPath};
use store::{ActiveTour, Status, TourStore};

pub use crate::config::APP_VERSION;

pub struct TourRowSummary {
    pub path: TourPath,
    pub title: &'static str,
    pub total: usize,
    pub done: bool,
    pub paused_at: Option<usize>,
}

pub fn with(
    nav: &Navigation,
    cx: &mut App,
    f: impl FnOnce(&mut Tour, &Navigation, &mut Context<Tour>),
) {
    if let Some(tour) = nav.tour.as_ref().and_then(|t| t.upgrade()) {
        tour.update(cx, |t, cx| f(t, nav, cx));
    }
}

pub fn tour_count() -> usize {
    TourPath::ALL.len()
}

const ANCHOR_WAIT: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Search {
    Searching,
    Found(AnchorRect),
    Missing,
}

struct Run {
    key: (TourPath, &'static str),
    attempt: u32,
    revealed: Option<u32>,
    searching_for: Option<(u32, Option<String>)>,
    anchor: Search,
    seen_once: bool,
    also: Option<AnchorRect>,
    panel: Option<Size<Pixels>>,
    layer: Option<Size<Pixels>>,
    last_scroll_view: Option<(Size<Pixels>, Pixels, Option<String>)>,
    started_on_board: Option<bool>,
    clicked: bool,
    sent: bool,
    saw_collapsed: bool,
    asked: bool,
    baseline: Option<Vec<String>>,
    revealed_agent: Option<String>,
    done: bool,
    _wait: Option<Task<()>>,
}

impl Run {
    fn new(key: (TourPath, &'static str)) -> Self {
        Self {
            key,
            attempt: 0,
            revealed: None,
            searching_for: None,
            anchor: Search::Searching,
            seen_once: false,
            also: None,
            panel: None,
            layer: None,
            last_scroll_view: None,
            started_on_board: None,
            clicked: false,
            sent: false,
            saw_collapsed: false,
            asked: false,
            baseline: None,
            revealed_agent: None,
            done: false,
            _wait: None,
        }
    }
}

pub struct Unmet {
    pub need: Need,
    pub notice: &'static str,
}

pub fn first_unmet(needs: &[Need], met: impl Fn(Need) -> bool) -> Option<Unmet> {
    let need = needs.iter().copied().find(|n| !met(*n))?;
    let notice = match need {
        Need::Server => {
            "The server isn’t answering. The tour waits here and picks up when it’s back."
        }
        Need::Project => "This step needs a project, and none is open yet.",
        Need::Lead => {
            "This project has no Lead Engineer yet. Turn it on under Settings → Lead Engineer."
        }
        Need::Engine => {
            "The Lead spawns agents on your default engine, and none is installed on this server yet."
        }
        Need::LeadPanel => "This step points at the Lead panel, which you’ve hidden.",
        Need::LeadStarted => {
            "The Lead starts with its first message, and this step needs it running."
        }
        Need::Task => "This step follows the first job you send the Lead, and none was sent.",
    };
    Some(Unmet { need, notice })
}

pub fn has_engine(binaries: Option<&[BinaryStatus]>) -> bool {
    binaries.is_none_or(|list| {
        list.iter().any(|b| {
            matches!(
                b.kind,
                BinaryKind::Claude
                    | BinaryKind::Codex
                    | BinaryKind::OpenCode
                    | BinaryKind::Antigravity
            ) && b.state == BinaryState::Ok
        })
    })
}

struct Frame {
    tour: ActiveTour,
    project: Option<String>,
    unmet: Option<Unmet>,
    target: Option<String>,
    also_target: Option<String>,
    done: bool,
    finished: bool,
}

struct SavedFocus {
    handle: FocusHandle,
    route: Route,
}

pub struct Tour {
    store: TourStore,
    release: Release,
    notes: ReleaseNotesStore,
    nav: Entity<Navigation>,
    lead_dock: Entity<crate::features::lead::dock::LeadDockView>,
    practice: Entity<PracticeBoard>,
    settings_dialog: Option<WeakEntity<ProjectSettings>>,
    closing_settings: bool,
    connection: Entity<Connection>,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    run: Option<Run>,
    decided: bool,
    suspended: bool,
    resume_open: bool,
    card_focus: FocusHandle,
    skip_step_focus: FocusHandle,
    restore_focus: Option<SavedFocus>,
    was_practice: bool,
    was_active: bool,
    focused_step: Option<(TourPath, &'static str)>,
    shown: Option<view::Shown>,
    nav_observe: Option<Subscription>,
    lead_observe: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Tour {
    pub fn new(
        config_dir: &Path,
        release: Release,
        io: &Io,
        nav: Entity<Navigation>,
        connection: Entity<Connection>,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let practice = cx.new(|_| PracticeBoard::new());
        let subscriptions = vec![
            cx.observe(&connection, |this, _, cx| {
                if this.active_step(this.nav.read(cx), cx) {
                    cx.notify();
                }
            }),
            cx.observe(&bootstrap, |this, _, cx| {
                this.launch(cx);
                this.start_owed_first_run(cx);
                if this.active_step(this.nav.read(cx), cx) {
                    cx.notify();
                }
            }),
            cx.observe(&practice, |this, _, cx| {
                if this.active_step(this.nav.read(cx), cx) {
                    cx.notify();
                }
            }),
            cx.subscribe(&nav, |this, _, event: &NavEvent, cx| this.on_nav(event, cx)),
        ];
        let lead_dock = nav.read(cx).lead_dock.clone();
        let mut this = Self {
            store: TourStore::load(config_dir, io),
            release,
            notes: ReleaseNotesStore::load(config_dir, io),
            nav,
            lead_dock,
            practice,
            settings_dialog: None,
            closing_settings: false,
            connection,
            bootstrap,
            run: None,
            decided: false,
            suspended: false,
            resume_open: false,
            card_focus: cx.focus_handle(),
            skip_step_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            restore_focus: None,
            was_practice: false,
            was_active: false,
            focused_step: None,
            shown: None,
            nav_observe: None,
            lead_observe: None,
            _subscriptions: subscriptions,
        };
        this.sync_nav_observe(cx);
        this
    }

    fn sync_nav_observe(&mut self, cx: &mut Context<Self>) {
        let watch =
            (!self.suspended && self.store.active().is_some()) || self.rings_callout_pending();
        match (watch, self.nav_observe.is_some()) {
            (true, false) => {
                let nav = self.nav.clone();
                let lead_dock = self.lead_dock.clone();
                self.nav_observe = Some(cx.observe(&nav, |_, _, cx| cx.notify()));
                self.lead_observe = Some(cx.observe(&lead_dock, |_, _, cx| cx.notify()));
            }
            (false, true) => {
                self.nav_observe = None;
                self.lead_observe = None;
            }
            _ => {}
        }
    }

    fn rings_callout_pending(&self) -> bool {
        !self.store.is_seen(RINGS_FEATURE)
    }

    fn rings_callout_ready(&self, nav: &Navigation, cx: &App) -> bool {
        if self.suspended
            || !self.decided
            || self.store.active().is_some()
            || self.notes.open.is_some()
            || !self.rings_callout_pending()
        {
            return false;
        }
        if nav.appearance.critters != CritterChoice::MatchTheme
            || nav.critter_set() != critter::Set::Ring
        {
            return false;
        }
        let sidebar_visible = nav.sidebar_width().is_some() || nav.drawer == Some(Drawer::Project);
        let Some(path) = nav.route.project_path().filter(|_| sidebar_visible) else {
            return false;
        };
        let own = nav.lead_for(path, cx).and_then(|l| l.workstream_id);
        nav.project_workstreams(path, cx)
            .into_iter()
            .any(|w| Some(&w.item.id) != own.as_ref() && !nav.archiving.contains(&w.item.id))
    }

    fn active_or_callout(&self, nav: &Navigation, cx: &App) -> Option<ActiveTour> {
        if self.suspended {
            return None;
        }
        if let Some(active) = self.store.active() {
            return Some(active);
        }
        if self.rings_callout_ready(nav, cx)
            && let Some(step) = steps::by_id(RINGS_STEP_ID)
        {
            return Some(ActiveTour {
                path: TourPath::WhatsNew,
                steps: vec![step],
                index: 0,
                step,
            });
        }
        None
    }

    pub fn dismiss_rings_callout(&mut self, cx: &mut Context<Self>) {
        self.store.mark_feature_seen(RINGS_FEATURE);
        self.sync_nav_observe(cx);
        cx.notify();
    }

    pub fn mark_critter_choice_picked(&mut self, cx: &mut Context<Self>) {
        if !self.store.is_seen(RINGS_FEATURE) {
            self.store.mark_feature_seen(RINGS_FEATURE);
            self.sync_nav_observe(cx);
            cx.notify();
        }
    }

    pub fn set_suspended(&mut self, suspended: bool, cx: &mut Context<Self>) {
        if self.suspended != suspended {
            self.suspended = suspended;
            if suspended {
                self.focused_step = None;
            }
            self.sync_nav_observe(cx);
            self.launch(cx);
            cx.notify();
        }
    }

    fn launch(&mut self, cx: &mut Context<Self>) {
        if self.decided || self.suspended {
            return;
        }
        let Some(bootstrap) = self.bootstrap.read(cx).current(cx) else {
            return;
        };
        if !matches!(bootstrap.config, ConfigSummary::Ready { .. }) {
            return;
        }
        self.decided = true;
        let stored = self.store.stored_at_launch;
        if self.nav.read(cx).appearance.critters != CritterChoice::MatchTheme {
            self.store.mark_feature_seen(RINGS_FEATURE);
        }
        if owes_first_run(stored, !bootstrap.projects.is_empty()) {
            self.store.owe_first_run(true);
        }
        self.notes.decide(self.release.notes.as_ref(), stored);
        self.start_owed_first_run(cx);
        self.sync_nav_observe(cx);
        cx.notify();
    }

    fn start_owed_first_run(&mut self, cx: &mut Context<Self>) {
        if !self.decided || self.suspended || !self.store.state.first_run_owed {
            return;
        }
        let listed = self.nav.read(cx).projects(cx).map(|p| !p.is_empty());
        let has_projects = listed.unwrap_or_else(|| {
            self.bootstrap
                .read(cx)
                .last()
                .is_some_and(|b| !b.projects.is_empty())
        });
        if !has_projects {
            return;
        }
        let start = starts_owed_first_run(true, has_projects, self.store.state.first_run.status);
        self.store.owe_first_run(false);
        if start {
            self.take_the_tour(cx);
        }
    }

    pub fn active_step(&self, nav: &Navigation, cx: &App) -> bool {
        self.active_or_callout(nav, cx).is_some()
    }

    pub fn intro_step(&self) -> bool {
        self.store
            .active()
            .filter(|_| !self.suspended)
            .is_some_and(|t| t.step.anchor.is_none())
    }

    pub fn practice_board(&self) -> Option<Entity<PracticeBoard>> {
        let active = self.store.active().filter(|_| !self.suspended)?;
        (active.step.reveal == Reveal::PracticeBoard).then(|| self.practice.clone())
    }

    pub fn over_dialog(&self) -> bool {
        self.store
            .active()
            .filter(|_| !self.suspended)
            .is_some_and(|t| t.step.reveal == Reveal::ProjectSettingsCheck)
    }

    pub fn summaries(&self) -> Vec<TourRowSummary> {
        TourPath::ALL
            .into_iter()
            .map(|path| {
                let p = self.store.progress(path);
                let paused = self.store.paused_for(path);
                let total = paused
                    .as_ref()
                    .map_or_else(|| path_steps(path).len(), |t| t.steps.len());
                TourRowSummary {
                    path,
                    title: path.title(),
                    total,
                    done: p.status == Status::Done,
                    paused_at: paused.map(|t| t.index + 1),
                }
            })
            .collect()
    }

    pub fn open_tour(&mut self, path: TourPath, cx: &mut Context<Self>) {
        self.notes.dismiss();
        if self.store.paused_for(path).is_some() {
            self.update_store(cx, |s| s.resume_path(path));
        } else {
            self.start_tour(path, cx);
        }
    }

    fn start_tour(&mut self, path: TourPath, cx: &mut Context<Self>) {
        self.start_tour_with(None, path, cx);
    }

    fn start_tour_with(
        &mut self,
        nav: Option<&Navigation>,
        path: TourPath,
        cx: &mut Context<Self>,
    ) {
        if path == TourPath::MergeQueue {
            self.practice.update(cx, |p, _| p.reset());
        }
        self.update_store_with(nav, cx, |s| s.start(path, &path_steps(path), None));
    }

    pub fn take_the_tour(&mut self, cx: &mut Context<Self>) {
        self.start_tour(TourPath::FirstRun, cx);
    }

    pub fn take_the_tour_in(&mut self, nav: &Navigation, cx: &mut Context<Self>) {
        self.start_tour_with(Some(nav), TourPath::FirstRun, cx);
    }

    pub fn take_merge_queue_tour(&mut self, cx: &mut Context<Self>) {
        self.notes.dismiss();
        self.start_tour(TourPath::MergeQueue, cx);
    }

    pub fn show_whats_new(&mut self, cx: &mut Context<Self>) {
        self.show_whats_new_with(None, cx);
    }

    pub fn show_whats_new_in(&mut self, nav: &Navigation, cx: &mut Context<Self>) {
        self.show_whats_new_with(Some(nav), cx);
    }

    fn show_whats_new_with(&mut self, nav: Option<&Navigation>, cx: &mut Context<Self>) {
        if let Some(entry) = self.release.notes.clone() {
            self.notes.reopen(entry);
            self.update_store_with(nav, cx, |s| s.pause());
        }
    }

    fn dismiss_release_notes(&mut self, cx: &mut Context<Self>) {
        self.notes.dismiss();
        cx.notify();
    }

    fn see_all_release_notes(&mut self, cx: &mut Context<Self>) {
        self.notes.see_all();
        cx.notify();
    }

    pub fn release_notes(&self) -> Option<&hyprlayer_models::ReleaseNotes> {
        self.release.notes.as_ref()
    }

    pub fn release_notes_in_settings(&self, entry: &hyprlayer_models::ReleaseNotes) -> bool {
        self.notes.in_settings(entry)
    }

    pub fn release_notes_card_says_it(&self) -> bool {
        self.notes.card_says_it()
    }

    pub fn release_notes_seen_in_settings(
        &mut self,
        entry: &hyprlayer_models::ReleaseNotes,
        cx: &mut Context<Self>,
    ) {
        self.notes.seen_in_settings(entry);
        cx.notify();
    }

    fn release_notes_shown(&self) -> Option<&hyprlayer_models::ReleaseNotes> {
        let busy = self.suspended || self.store.active().is_some();
        self.notes.open.as_ref().filter(|_| !busy)
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.update_store(cx, |s| s.resume());
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.pause_with(None, cx);
    }

    pub fn pause_in(&mut self, nav: &Navigation, cx: &mut Context<Self>) {
        self.pause_with(Some(nav), cx);
    }

    fn pause_with(&mut self, nav: Option<&Navigation>, cx: &mut Context<Self>) {
        let callout = self.store.active().is_none()
            && match nav {
                Some(nav) => self.rings_callout_ready(nav, cx),
                None => self.rings_callout_ready(self.nav.read(cx), cx),
            };
        if callout {
            self.dismiss_rings_callout(cx);
            return;
        }
        self.update_store_with(nav, cx, |s| s.pause());
    }

    fn on_settings_dialog_closed(&mut self, cx: &mut Context<Self>) {
        self.settings_dialog = None;
        if self.closing_settings {
            return;
        }
        if self.over_dialog() {
            self.pause(cx);
        }
    }

    fn update_store(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut TourStore)) {
        self.update_store_with(None, cx, f);
    }

    fn update_store_with(
        &mut self,
        nav: Option<&Navigation>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TourStore),
    ) {
        let active = |this: &Self, cx: &App| match nav {
            Some(nav) => this.active_step(nav, cx),
            None => this.active_step(this.nav.read(cx), cx),
        };
        let was_active = active(self, cx);
        let was_practice = self.practice_board().is_some();
        let was_step = self.store.active().map(|t| t.step.id);
        f(&mut self.store);
        self.resume_open = false;
        let is_active = active(self, cx);
        let is_practice = self.practice_board().is_some();
        let is_step = self.store.active().map(|t| t.step.id);
        if !is_practice {
            self.practice.update(cx, |p, _| p.reset());
        }
        if !was_active && is_active {
            let nav = self.nav.clone();
            cx.defer(move |cx| {
                nav.update(cx, |n, cx| n.note_tour_opened(cx));
            });
        }
        if was_practice || is_practice || was_step != is_step {
            let nav = self.nav.clone();
            cx.defer(move |cx| {
                let board = nav.read(cx).board.clone();
                board.update(cx, |b, cx| {
                    b.cancel_drag(cx);
                    b.close_detail_popover(cx);
                });
                nav.update(cx, |_, cx| cx.notify());
            });
        }
        self.sync_nav_observe(cx);
        cx.notify();
    }

    pub fn whats_new_version(&self) -> Option<String> {
        self.release.notes.as_ref().map(|e| e.version.clone())
    }

    fn on_nav(&mut self, event: &NavEvent, cx: &mut Context<Self>) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        let project = tour_project(self.nav.read(cx), &self.store, cx);
        match event {
            NavEvent::ProjectClicked(path) if Some(path) == project.as_ref() => run.clicked = true,
            NavEvent::LeadMessaged(path) if Some(path) == project.as_ref() => run.sent = true,
            _ => return,
        }
        let sending = self.store.active().is_some_and(|t| {
            t.step.try_it.as_ref().map(|t| t.signal) == Some(Signal::LeadMessageSent)
        });
        if let (true, NavEvent::LeadMessaged(path)) = (sending, event) {
            let present = {
                let nav = self.nav.read(cx);
                let own = nav.lead_for(path, cx).and_then(|l| l.workstream_id);
                nav.project_workstreams(path, cx)
                    .into_iter()
                    .map(|w| w.item.id)
                    .filter(|id| Some(id) != own.as_ref())
                    .collect()
            };
            self.store
                .set_task_sent_at(crate::format::now_ms() as i64, present);
            self.nav.update(cx, |n, cx| {
                n.lead_dock.update(cx, |d, _| d.dock.expand_on_send = None);
            });
        }
        cx.notify();
    }

    fn observe_anchor(
        &mut self,
        key: (TourPath, &'static str),
        anchor: Option<AnchorRect>,
        also: Option<AnchorRect>,
        layer: Size<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.run.as_mut().filter(|r| r.key == key) else {
            return;
        };
        if run.layer != Some(layer) {
            run.layer = Some(layer);
            cx.notify();
        }
        let next = match anchor {
            _ if run.searching_for.is_none() => run.anchor,
            Some(b) => {
                run.seen_once = true;
                Search::Found(b)
            }
            None if run.seen_once => Search::Missing,
            None => run.anchor,
        };
        if next != run.anchor || also != run.also {
            run.anchor = next;
            run.also = also;
            cx.notify();
        }
    }

    fn observe_panel(
        &mut self,
        key: (TourPath, &'static str),
        size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.run.as_mut().filter(|r| r.key == key) else {
            return;
        };
        if run.panel != Some(size) {
            run.panel = Some(size);
            cx.notify();
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.store.active()
            && active.step.reveal == Reveal::PracticeBoard
        {
            let step_id = active.step.id;
            self.practice
                .update(cx, |p, cx| p.restore_step(step_id, cx));
        }
        if let Some(run) = self.run.as_mut() {
            run.attempt += 1;
        }
        cx.notify();
    }

    fn restore_focus_on_exit(
        &mut self,
        force_shell: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.restore_focus.take();
        let nav = self.nav.clone();
        window.defer(cx, move |window, cx| {
            restore_focus_after_tour(nav, saved, force_shell, window, cx);
        });
    }

    fn close_settings_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.over_dialog() {
            return;
        }
        let Some(dialog) = self.settings_dialog.take() else {
            return;
        };
        if dialog.upgrade().is_none() {
            return;
        }
        self.closing_settings = true;
        let this = cx.entity().downgrade();
        let nav = self.nav.clone();
        let in_practice = self.practice_board().is_some();
        let saved = (!in_practice).then(|| self.restore_focus.take()).flatten();
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                window.close_dialog(cx);
            }
            if in_practice {
                focus_shell_or_practice(&nav, window, cx);
            } else {
                restore_focus_after_tour(nav, saved, true, window, cx);
            }
            let _ = this.update(cx, |this, _| {
                this.closing_settings = false;
            });
        });
    }

    fn scroll_target_into_view(
        &self,
        anchor: Option<Anchor>,
        target: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match anchor {
            Some(Anchor::PracticeReview) => {
                let board = self.nav.read(cx).board.clone();
                window.defer(cx, move |window, cx| {
                    board.update(cx, |b, cx| b.scroll_to_column(Column::Review, window, cx));
                });
            }
            Some(Anchor::PracticeOk) => {
                let board = self.nav.read(cx).board.clone();
                let column = if target == Some("queue-cards:merged") {
                    Column::Merged
                } else {
                    Column::Waiting
                };
                window.defer(cx, move |window, cx| {
                    board.update(cx, |b, cx| b.scroll_to_column(column, window, cx));
                });
            }
            Some(Anchor::LeadPanelHost) => {
                let dock = self.lead_dock.clone();
                window.defer(cx, move |_, cx| {
                    dock.update(cx, |d, cx| {
                        d.scroll_panel_to("lead-panel-host");
                        cx.notify();
                    });
                });
            }
            Some(Anchor::LeadPanelRunning) => {
                let dock = self.lead_dock.clone();
                window.defer(cx, move |_, cx| {
                    dock.update(cx, |d, cx| {
                        d.scroll_panel_to("lead-panel-running");
                        cx.notify();
                    });
                });
            }
            _ => {}
        }
    }

    fn frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Frame> {
        self.close_settings_if_needed(window, cx);
        let tour = self
            .active_or_callout(self.nav.read(cx), cx)
            .filter(|t| t.path != TourPath::WhatsNew || !window.has_active_dialog(cx));
        let was_active = self.was_active;
        self.was_active = tour.is_some();
        let in_practice = tour
            .as_ref()
            .is_some_and(|t| t.step.reveal == Reveal::PracticeBoard);
        let left_practice = self.was_practice && !in_practice;
        if left_practice {
            self.was_practice = false;
            self.focused_step = None;
            if !self.over_dialog() && !self.closing_settings {
                self.restore_focus_on_exit(false, window, cx);
            }
        }
        let Some(tour) = tour else {
            self.run = None;
            if !left_practice
                && !self.closing_settings
                && self.settings_dialog.is_none()
                && (was_active || self.restore_focus.is_some())
            {
                self.restore_focus_on_exit(false, window, cx);
            }
            return None;
        };
        let key = (tour.path, tour.step.id);
        if in_practice {
            let entering = !self.was_practice;
            if entering {
                self.was_practice = true;
                if self.restore_focus.is_none() {
                    let nav = self.nav.read(cx);
                    let board_focus = nav.board.read(cx).focus.clone();
                    let route = nav.route.clone();
                    self.restore_focus = window
                        .focused(cx)
                        .filter(|f| {
                            *f != board_focus
                                && *f != self.card_focus
                                && *f != self.skip_step_focus
                                && f.is_rendered(window)
                        })
                        .map(|handle| SavedFocus { handle, route });
                }
                let nav = self.nav.clone();
                window.defer(cx, move |window, cx| {
                    nav.update(cx, |n, cx| n.close_for_practice(window, cx));
                });
            }
            if entering || self.focused_step != Some(key) {
                self.focused_step = Some(key);
                let nav = self.nav.clone();
                window.defer(cx, move |window, cx| {
                    let n = nav.read(cx);
                    if n.in_practice(cx) && !n.status_open && !n.board.read(cx).context_menu_open()
                    {
                        let focus = n.board.read(cx).focus.clone();
                        focus.focus(window, cx);
                    }
                });
            }
            let step_id = tour.step.id;
            self.practice.update(cx, |p, cx| p.sync_step(step_id, cx));
        }
        if self.run.as_ref().is_none_or(|r| r.key != key) {
            self.run = Some(Run::new(key));
        }
        let nav = self.nav.read(cx);
        let project = tour_project(nav, &self.store, cx);
        let git_project = tour_git_project(nav, &self.store, cx);
        let on_board = project.is_some()
            && nav.route.project_path() == project.as_deref()
            && nav.route.item().is_none();
        let server = matches!(self.connection.read(cx).status(), Link::Connected { .. });
        let lead_view = project.as_deref().and_then(|p| nav.lead_for(p, cx));
        let lead = lead_view.is_some();
        let lead_expanded = project
            .as_deref()
            .zip(lead_view.as_ref())
            .is_some_and(|(p, l)| nav.lead_expanded(p, l, cx));
        let asking = nav.lead_asking(cx);
        let own = lead_view.as_ref().and_then(|l| l.workstream_id.clone());
        let listed = nav.workstreams.read(cx).last().is_some();
        let workstreams: Vec<_> = project
            .as_deref()
            .map(|p| nav.project_workstreams(p, cx))
            .unwrap_or_default()
            .into_iter()
            .filter(|w| Some(&w.item.id) != own.as_ref())
            .collect();
        let state = &self.store.state;
        let tour_ws = state.tour_workstream_id.clone();
        let adopt = state
            .task_sent_at
            .filter(|_| tour.path == TourPath::FirstRun && tour_ws.is_none())
            .and_then(|sent| {
                let archived = nav.archived.read(cx).last();
                let candidates = workstreams.iter().map(|w| &w.item).chain(
                    archived
                        .into_iter()
                        .flatten()
                        .map(|a| &a.item)
                        .filter(|w| Some(w.project_path.as_str()) == project.as_deref()),
                );
                task::task_workstream(sent as f64, own.as_deref(), candidates, &state.task_exclude)
            });
        let tour_ws = tour_ws.or(adopt.clone());
        let task_agent = state
            .task_sent_at
            .filter(|_| tour.step.reveal == Reveal::TourAgentTab)
            .and_then(|sent| {
                let sessions = nav.sessions.read(cx).last().map_or(&[][..], |s| &s[..]);
                let lead_session = lead_view.as_ref().and_then(|l| l.session_id.as_deref());
                task::task_agent(sent as f64, lead_session, sessions).map(|a| a.session.clone())
            });
        let task_gone = tour_ws
            .as_ref()
            .is_some_and(|id| listed && !workstreams.iter().any(|w| &w.item.id == id));
        let finished =
            tour.step.reveal == Reveal::TourAgentTab && task_gone && task_agent.is_none();
        let engine = has_engine(self.bootstrap.read(cx).last().map(|b| &b.binaries[..]));
        let lead_panel = !nav.state.lead_panel_hidden;
        let lead_started = lead_view.as_ref().is_some_and(|l| l.session_id.is_some());
        let task_sent = state.task_sent_at.is_some();
        let unmet = first_unmet(tour.step.needs, |need| match need {
            Need::Server => server,
            Need::Project => project.is_some(),
            Need::Lead => lead,
            Need::Engine => engine,
            Need::LeadPanel => lead_panel,
            Need::LeadStarted => lead_started,
            Need::Task => task_sent,
        });
        let practice_merged = self.practice.read(cx).is_merged();
        let practice_added = self.practice.read(cx).is_export_added();
        let practice_ordered = self.practice.read(cx).is_export_first();
        let practice_checked = self.practice.read(cx).is_check_failed();
        let allow_freeze = tour.step.anchor != Some(Anchor::PracticeOk);
        let frozen = allow_freeze
            .then(|| {
                self.run
                    .as_ref()
                    .filter(|r| r.done || r.clicked)
                    .and_then(|r| r.searching_for.as_ref())
                    .map(|(_, target)| target.clone())
            })
            .flatten();
        let practice_can_complete = tour.step.reveal != Reveal::PracticeBoard
            || self.practice.read(cx).can_complete(tour.step.id);
        let target = if !practice_can_complete {
            None
        } else {
            frozen.unwrap_or_else(|| {
                tour.step
                    .anchor
                    .and_then(|a| tracker_id(a, project.as_deref(), practice_merged, nav))
            })
        };
        let also_target = tour
            .step
            .also
            .as_ref()
            .and_then(|a| tracker_id(a.anchor, project.as_deref(), practice_merged, nav));
        let blocked = unmet.is_some() || finished;
        let run = self.run.as_mut().expect("set above");
        let started_on_board = *run.started_on_board.get_or_insert(on_board);
        run.saw_collapsed |= !lead_expanded;
        run.asked |= asking;
        if run.baseline.is_none() && (lead || listed) {
            let driving = lead_view.iter().flat_map(|l| l.driving.iter().cloned());
            run.baseline = Some(
                driving
                    .chain(workstreams.iter().map(|w| w.item.id.clone()))
                    .collect(),
            );
        }
        let signal = tour.step.try_it.as_ref().map(|t| t.signal);
        let spawned = run
            .baseline
            .as_ref()
            .filter(|_| signal == Some(Signal::AgentSpawned))
            .and_then(|b| {
                task::agent_spawned(b, lead_view.as_ref(), &workstreams, tour_ws.as_deref())
            });
        run.done |= match signal {
            Some(Signal::LeadOpened) => on_board && (run.clicked || !started_on_board),
            Some(Signal::LeadMessageSent) => run.sent,
            Some(Signal::LeadExpanded) => run.saw_collapsed && lead_expanded,
            Some(Signal::AgentSpawned) => spawned.is_some(),
            Some(Signal::LeadAnswered) => task::lead_answered(
                run.asked,
                asking,
                tour_ws.as_deref(),
                listed.then_some(&workstreams[..]),
            ),
            Some(Signal::PracticeAdded) => practice_added,
            Some(Signal::PracticeOrdered) => practice_ordered,
            Some(Signal::PracticeChecked) => practice_checked,
            Some(Signal::PracticeMerged) => practice_merged,
            Some(Signal::ProjectAdded | Signal::LeadPanelAdjusted) | None => false,
        };
        let done = run.done;
        let agent = task_agent.as_ref().map(|s| s.id.clone());
        let reveal = !blocked && (run.revealed != Some(run.attempt) || run.revealed_agent != agent);
        run.revealed = (!blocked).then_some(run.attempt);
        run.revealed_agent = agent;
        let scroll_view = (window.viewport_size(), window.rem_size(), target.clone());
        let needs_scroll = !blocked && run.last_scroll_view.as_ref() != Some(&scroll_view);
        if needs_scroll {
            run.last_scroll_view = Some(scroll_view);
        }
        let wanted =
            (!blocked && tour.step.anchor.is_some()).then(|| (run.attempt, target.clone()));
        let mut start_search_timer = false;
        if run.searching_for != wanted {
            run.searching_for = wanted.clone();
            run.seen_once = false;
            run.anchor = wanted
                .as_ref()
                .map_or(Search::Missing, |_| Search::Searching);
            start_search_timer = wanted.is_some();
        }
        if start_search_timer {
            let run = self.run.as_mut().expect("set above");
            run._wait = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(ANCHOR_WAIT).await;
                let _ = this.update(cx, |this, cx| {
                    let searching = this
                        .run
                        .as_mut()
                        .filter(|r| r.key == key && r.anchor == Search::Searching);
                    if let Some(run) = searching {
                        run.anchor = Search::Missing;
                        cx.notify();
                    }
                });
            }));
        }
        if reveal {
            match tour.step.reveal {
                Reveal::ProjectBoard | Reveal::LeadExpanded => {
                    if let Some(path) = project.clone() {
                        let nav = self.nav.clone();
                        let expanded = tour.step.reveal == Reveal::LeadExpanded;
                        window.defer(cx, move |_, cx| {
                            nav.update(cx, |n, cx| n.reveal_lead(&path, expanded, cx))
                        });
                    }
                }
                Reveal::TourAgentTab => {
                    if let Some(path) = project.clone() {
                        let nav = self.nav.clone();
                        let workstream = tour_ws.clone();
                        window.defer(cx, move |_, cx| {
                            nav.update(cx, |n, cx| {
                                reveal_agent(n, &path, task_agent, workstream, cx)
                            })
                        });
                    }
                }
                Reveal::ProjectSettingsCheck => {
                    let existing = self
                        .settings_dialog
                        .as_ref()
                        .and_then(WeakEntity::upgrade)
                        .is_some();
                    if !existing {
                        let nav = self.nav.clone();
                        let this = cx.entity().downgrade();
                        let on_close_this = this.clone();
                        window.defer(cx, move |window, cx| {
                            let dialog = nav.update(cx, |n, cx| {
                                n.open_tour_project_settings(
                                    git_project.as_deref(),
                                    move |cx| {
                                        let _ = on_close_this.update(cx, |t, cx| {
                                            t.on_settings_dialog_closed(cx);
                                        });
                                    },
                                    window,
                                    cx,
                                )
                            });
                            let _ = this.update(cx, |t, cx| {
                                t.settings_dialog = Some(dialog.downgrade());
                                cx.notify();
                            });
                        });
                    }
                }
                Reveal::PracticeBoard | Reveal::None => {}
            }
        }
        if needs_scroll {
            self.scroll_target_into_view(tour.step.anchor, target.as_deref(), window, cx);
        }
        if let Some(id) = spawned
            .or(adopt)
            .filter(|id| self.store.state.tour_workstream_id.as_ref() != Some(id))
        {
            self.store.set_tour_workstream(id);
        }
        Some(Frame {
            tour,
            project,
            unmet,
            target,
            also_target,
            done,
            finished,
        })
    }

    pub fn dump(&self, cx: &App) -> Value {
        let progress = |p: &store::Progress| json!({ "status": status_name(p.status), "stepIds": p.step_ids, "index": p.index });
        let summary = |t: &ActiveTour| json!({ "path": t.path, "step": t.step.id, "index": t.index, "total": t.steps.len() });
        let s = &self.store.state;
        let practice_merged = self.practice.read(cx).is_merged();
        let nav = self.nav.read(cx);
        let active = self.active_or_callout(nav, cx).map(|t| {
            let run = self.run.as_ref().filter(|r| r.key == (t.path, t.step.id));
            let project = tour_project(nav, &self.store, cx);
            let target = t
                .step
                .anchor
                .and_then(|a| tracker_id(a, project.as_deref(), practice_merged, nav));
            let anchor = run.map(|r| match r.anchor {
                Search::Searching => "searching",
                Search::Found(_) => "found",
                Search::Missing => "missing",
            });
            let try_it = t.step.try_it.as_ref().map(|_| {
                if run.is_some_and(|r| r.done) {
                    "done"
                } else {
                    "waiting"
                }
            });
            json!({
                "path": t.path,
                "step": t.step.id,
                "index": t.index,
                "total": t.steps.len(),
                "project": project,
                "anchor": t.step.anchor.map(Anchor::id),
                "target": target,
                "search": anchor,
                "tryIt": try_it,
                "attempt": run.map(|r| r.attempt),
            })
        });
        json!({
            "firstRun": progress(&s.first_run),
            "mergeQueue": progress(&s.merge_queue),
            "lastSeenVersion": s.last_seen_version,
            "seen": s.seen,
            "projectPath": s.project_path,
            "tourWorkstreamId": s.tour_workstream_id,
            "taskSent": s.task_sent_at.is_some(),
            "practice": self.practice_board().is_some(),
            "active": active,
            "view": view::dump(self),
            "paused": self.store.paused().map(|t| summary(&t)),
            "resumeOpen": self.resume_open,
            "skipped": steps::STEPS.iter().filter_map(|s| {
                steps::skipped(s).map(|reason| json!({ "id": s.id, "reason": reason }))
            }).collect::<Vec<_>>(),
            "storedAtLaunch": self.store.stored_at_launch,
            "firstRunOwed": s.first_run_owed,
            "releaseNotes": {
                "seenVersion": self.notes.seen_version(),
                "open": self.notes.open.as_ref().map(|e| e.version.clone()),
                "shown": self.release_notes_shown().map(|e| json!({
                    "label": view::release_label(e),
                    "summary": e.summary,
                    "title": e.title(),
                    "notes": e.all_notes().into_iter().take(release_notes::SHOWN_NOTES).collect::<Vec<_>>(),
                    "seeAll": e.all_notes().len() > release_notes::SHOWN_NOTES,
                })),
            },
            "decided": self.decided,
            "suspended": self.suspended,
        })
    }
}

pub(super) fn focus_shell_or_practice(nav: &Entity<Navigation>, window: &mut Window, cx: &mut App) {
    let nav_ref = nav.read(cx);
    let target = if nav_ref.in_practice(cx) {
        nav_ref.board.read(cx).focus.clone()
    } else {
        crate::features::review::focus(nav_ref, cx).unwrap_or_else(|| nav_ref.focus_handle(cx))
    };
    target.focus(window, cx);
}

fn restore_focus_after_tour(
    nav: Entity<Navigation>,
    saved: Option<SavedFocus>,
    force_shell: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let hosts_modal = {
        let hosts = nav.read(cx).hosts.read(cx);
        hosts.dialog_visible(cx) || hosts.confirm.is_some() || hosts.prompt().is_some()
    };
    if hosts_modal {
        return;
    }
    let nav_ref = nav.read(cx);
    if nav_ref.in_practice(cx) {
        return;
    }
    if let Some(saved) = saved
        && saved.route == nav_ref.route
        && saved.handle.is_rendered(window)
    {
        saved.handle.focus(window, cx);
        return;
    }
    let live_focus = window.focused(cx).is_some_and(|f| f.is_rendered(window));
    if force_shell || !live_focus {
        focus_shell_or_practice(&nav, window, cx);
    }
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::New => "new",
        Status::Active => "active",
        Status::Paused => "paused",
        Status::Done => "done",
        Status::Skipped => "skipped",
    }
}

fn tour_project(nav: &Navigation, store: &TourStore, cx: &App) -> Option<String> {
    let projects = nav.projects(cx)?;
    let known = |p: Option<&str>| {
        p.filter(|p| projects.iter().any(|x| x.path == *p))
            .map(str::to_string)
    };
    known(nav.route.project_path())
        .or_else(|| known(store.state.project_path.as_deref()))
        .or_else(|| projects.first().map(|p| p.path.clone()))
}

fn tour_git_project(nav: &Navigation, store: &TourStore, cx: &App) -> Option<String> {
    let projects = nav.projects(cx)?;
    let git = |p: Option<&str>| {
        p.filter(|p| projects.iter().any(|x| x.path == *p && x.source.is_git()))
            .map(str::to_string)
    };
    git(nav.route.project_path())
        .or_else(|| git(store.state.project_path.as_deref()))
        .or_else(|| {
            projects
                .iter()
                .find(|p| p.source.is_git())
                .map(|p| p.path.clone())
        })
}

fn tracker_id(
    anchor: Anchor,
    project: Option<&str>,
    practice_merged: bool,
    nav: &Navigation,
) -> Option<String> {
    match anchor {
        Anchor::ProjectsAdd => Some("projects-add".into()),
        Anchor::SidebarProject => project.map(|p| {
            match nav.route.project_path() == Some(p)
                && (nav.sidebar_width().is_some() || nav.drawer == Some(Drawer::Project))
            {
                true => format!("projects-lead:{p}"),
                false => format!("projects:{p}"),
            }
        }),
        Anchor::SidebarRing => Some("sidebar.ring".into()),
        Anchor::LeadDock => Some("lead-dock".into()),
        Anchor::LeadDockInput => Some("lead-dock-input".into()),
        Anchor::LeadPanelQueue => Some("lead-panel".into()),
        Anchor::StatusbarServer => Some("status".into()),
        Anchor::AgentTab => {
            let (_, tabs) = nav.current_tabs()?;
            let pane = tabs.focused;
            let tab = tabs.active_tab()?;
            agent_tab(tab).then(|| format!("tab:{pane}:{}", tab.id))
        }
        Anchor::LeadDockExpand => Some("lead-dock-expand".into()),
        Anchor::LeadPanelRunning => Some("lead-panel-running".into()),
        Anchor::LeadPanelHost => Some("lead-panel-host".into()),
        Anchor::LeadPanelEdge => Some("lead-panel-edge".into()),
        Anchor::PracticeReview => Some("queue-cards:review".into()),
        Anchor::PracticeOk => Some(if practice_merged {
            "queue-cards:merged".into()
        } else {
            "queue-cards:waiting".into()
        }),
        Anchor::ProjectSettingsCheck => Some("psettings-check-section".into()),
        Anchor::ProjectSettingsMerge => Some("psettings-nav:merge".into()),
    }
}

fn agent_tab(tab: &crate::tabs::tree::Tab) -> bool {
    let key = tab.spec.key.as_deref();
    match tab.spec.kind.as_str() {
        crate::features::terminal::TERMINAL => key.is_some_and(|k| k.starts_with("agent:")),
        crate::tabs::tree::SESSION => key.is_some(),
        _ => false,
    }
}

fn reveal_agent(
    nav: &mut Navigation,
    project: &str,
    agent: Option<Session>,
    workstream: Option<String>,
    cx: &mut Context<Navigation>,
) {
    if let Some(session) = agent {
        return nav.open_listed_session(&session, project, cx);
    }
    let Some(ws) = workstream else {
        return;
    };
    nav.go(Route::workstream(project, &ws), cx);
    let shown = nav
        .state
        .tabs
        .get(&ws)
        .and_then(|t| t.tabs.iter().find(|tab| agent_tab(tab)))
        .map(|tab| tab.id);
    let newest = || {
        let sessions = nav.sessions.read(cx).last()?;
        sessions
            .iter()
            .filter(|a| a.session.workstream_id == ws)
            .max_by(|a, b| a.session.started_at.total_cmp(&b.session.started_at))
            .map(|a| a.session.clone())
    };
    match (shown, shown.is_none().then(newest).flatten()) {
        (Some(tab), _) => {
            nav.tabs(&ws).focus_tab(tab);
            nav.save();
            cx.notify();
        }
        (None, Some(session)) => nav.open_listed_session(&session, project, cx),
        (None, None) => {}
    }
}

fn chords(text: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let parts = chord_parts(text, cfg!(target_os = "macos"));
    let out = parts.iter().map(|(part, _)| part.as_str()).collect();
    let ranges = parts
        .iter()
        .scan(0, |end, (part, chord)| {
            let start = *end;
            *end += part.len();
            Some((start..*end, *chord))
        })
        .filter(|(range, chord)| *chord && !range.is_empty())
        .map(|(range, _)| range)
        .collect();
    (out, ranges)
}

fn chord_parts(text: &str, mac: bool) -> Vec<(String, bool)> {
    let marker = text
        .split_once("{chord:")
        .and_then(|(before, after)| Some((before, after.split_once('}')?)));
    match marker {
        Some((before, (id, rest))) => [
            (before.to_string(), false),
            (crate::keymap::chord_text(id, mac), true),
        ]
        .into_iter()
        .chain(chord_parts(rest, mac))
        .collect(),
        None => vec![(text.to_string(), false)],
    }
}

fn step_body(step: &Step) -> Vec<(String, Vec<std::ops::Range<usize>>)> {
    step.body
        .split("\n\n")
        .filter(|p| !p.is_empty())
        .map(chords)
        .collect()
}
