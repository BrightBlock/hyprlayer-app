//! The guided tour (`features/tour`): first run, what's new, the card that offers it, and the
//! status bar's Resume. One entity, owned by the desktop and drawn over the shell.

mod place;
pub mod release_notes;
mod selection;
pub mod steps;
mod store;
mod task;
mod view;

use std::path::Path;
use std::time::Duration;

use gpui::{App, Bounds, Context, Entity, FocusHandle, Pixels, Size, Subscription, Task, Window};
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
use hyprlayer_models::Session;
use serde_json::{Value, json};

use crate::connection::{Connection, Status as Link};
use crate::io::Io;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use crate::query::Query;
use release_notes::{Release, ReleaseNotesStore};
use selection::{card_content, owes_first_run, path_steps, starts_owed_first_run};
use steps::{Anchor, Need, Reveal, Signal, Step, TourPath};
use store::{ActiveTour, Status, TourStore};

pub use crate::config::APP_VERSION;

/// Runs `f` on the shell's tour, as quick settings' Help links do.
pub fn with(nav: &Navigation, cx: &mut App, f: impl FnOnce(&mut Tour, &mut Context<Tour>)) {
    if let Some(tour) = nav.tour.as_ref().and_then(|t| t.upgrade()) {
        tour.update(cx, f);
    }
}

/// Help › Take the tour's meta: first run's length in this client.
pub fn first_run_length() -> usize {
    path_steps(TourPath::FirstRun).len()
}

/// How long a step waits for its anchor after a reveal before it shows unanchored.
const ANCHOR_WAIT: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Search {
    Searching,
    Found(Bounds<Pixels>),
    Missing,
}

/// The active step's moment-to-moment state, rebuilt when the step changes.
struct Run {
    key: (TourPath, &'static str),
    /// Bumped by "Try again" and "Take me there": the reveal and the search run again.
    attempt: u32,
    revealed: Option<u32>,
    /// What the anchor search is for: the attempt and the tracked id.
    searching_for: Option<(u32, Option<String>)>,
    anchor: Search,
    seen_once: bool,
    also: Option<Bounds<Pixels>>,
    panel: Option<Size<Pixels>>,
    /// The tour's layer: the window less the frame's shadow on Linux.
    layer: Option<Size<Pixels>>,
    started_on_board: Option<bool>,
    clicked: bool,
    sent: bool,
    saw_collapsed: bool,
    /// The Lead asked a question during the step.
    asked: bool,
    /// The workstreams there when the step started, which no spawn made.
    baseline: Option<Vec<String>>,
    /// The task agent the last reveal opened; a new one reveals again.
    revealed_agent: Option<String>,
    /// Once done, a step stays done.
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

/// An unknown list counts as installed, so the tour never blocks on a read still in flight.
pub fn has_engine(binaries: Option<&[BinaryStatus]>) -> bool {
    binaries.is_none_or(|list| {
        list.iter().any(|b| {
            matches!(
                b.kind,
                BinaryKind::Claude | BinaryKind::Codex | BinaryKind::OpenCode
            ) && b.state == BinaryState::Ok
        })
    })
}

/// What the active step shows this frame, worked out from the shell's state.
struct Frame {
    tour: ActiveTour,
    project: Option<String>,
    unmet: Option<Unmet>,
    target: Option<String>,
    also_target: Option<String>,
    done: bool,
    /// The task's agent finished and its workstream is archived, so its tab is gone.
    finished: bool,
}

pub struct Tour {
    store: TourStore,
    release: Release,
    notes: ReleaseNotesStore,
    nav: Entity<Navigation>,
    lead_dock: Entity<crate::features::lead::dock::LeadDockView>,
    connection: Entity<Connection>,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    run: Option<Run>,
    /// `useTourLaunch` decides once per launch.
    decided: bool,
    /// While setup shows, the tour neither launches nor draws.
    suspended: bool,
    resume_open: bool,
    card_focus: FocusHandle,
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
        let subscriptions = vec![
            cx.observe(&connection, |this, _, cx| {
                if this.active_step() {
                    cx.notify();
                }
            }),
            cx.observe(&bootstrap, |this, _, cx| {
                this.launch(cx);
                this.start_owed_first_run(cx);
                if this.active_step() {
                    cx.notify();
                }
            }),
            cx.subscribe(&nav, |this, _, event: &NavEvent, cx| this.on_nav(event, cx)),
        ];
        let lead_dock = nav.read(cx).lead_dock.clone();
        let mut this = Self {
            store: TourStore::load(config_dir, &release.version, io),
            release,
            notes: ReleaseNotesStore::load(config_dir, io),
            nav,
            lead_dock,
            connection,
            bootstrap,
            run: None,
            decided: false,
            suspended: false,
            resume_open: false,
            card_focus: cx.focus_handle(),
            shown: None,
            nav_observe: None,
            lead_observe: None,
            _subscriptions: subscriptions,
        };
        this.sync_nav_observe(cx);
        this
    }

    fn sync_nav_observe(&mut self, cx: &mut Context<Self>) {
        match (self.active_step(), self.nav_observe.is_some()) {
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

    pub fn set_suspended(&mut self, suspended: bool, cx: &mut Context<Self>) {
        if self.suspended != suspended {
            self.suspended = suspended;
            self.sync_nav_observe(cx);
            self.launch(cx);
            cx.notify();
        }
    }

    /// After the first live read with the CLI configured: the release notes card decides, and a new
    /// install's first run waits for a project.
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
        if owes_first_run(stored, !bootstrap.projects.is_empty()) {
            self.store.owe_first_run(true);
        }
        self.notes.decide(self.release.notes.as_ref(), stored);
        self.start_owed_first_run(cx);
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

    pub fn active_step(&self) -> bool {
        !self.suspended && self.store.active().is_some()
    }

    /// Help › Take the tour: first run, always from step 1.
    pub fn take_the_tour(&mut self, cx: &mut Context<Self>) {
        self.update_store(cx, |s| {
            s.start(TourPath::FirstRun, &path_steps(TourPath::FirstRun), None)
        });
    }

    /// Help › What's new: this build's release notes, else the walkthrough card, which replays
    /// the newest version's steps once nothing is new.
    pub fn show_whats_new(&mut self, cx: &mut Context<Self>) {
        match self.release.notes.clone() {
            Some(entry) => {
                self.notes.reopen(entry);
                // The notes card waits behind a running tour or the walkthrough card.
                self.update_store(cx, |s| {
                    s.pause();
                    s.card_open = false;
                });
            }
            None => self.update_store(cx, |s| s.open_card()),
        }
    }

    /// The notes card's Feature tours: the walkthrough card in its place.
    fn show_feature_tours(&mut self, cx: &mut Context<Self>) {
        self.notes.dismiss();
        self.update_store(cx, |s| s.open_card());
    }

    fn dismiss_release_notes(&mut self, cx: &mut Context<Self>) {
        self.notes.dismiss();
        cx.notify();
    }

    fn see_all_release_notes(&mut self, cx: &mut Context<Self>) {
        self.notes.see_all();
        cx.notify();
    }

    /// This build's changelog entry, which Settings › About lists.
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

    /// The card waits while the tour or its card is up.
    fn release_notes_shown(&self) -> Option<&hyprlayer_models::ReleaseNotes> {
        let busy = self.suspended || self.store.card_open || self.store.active().is_some();
        self.notes.open.as_ref().filter(|_| !busy)
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.update_store(cx, |s| s.resume());
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.update_store(cx, |s| s.pause());
    }

    fn update_store(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut TourStore)) {
        f(&mut self.store);
        self.resume_open = false;
        self.sync_nav_observe(cx);
        cx.notify();
    }

    /// Help › What's new's meta: the version it opens on.
    pub fn whats_new_version(&self) -> Option<String> {
        match &self.release.notes {
            Some(entry) => Some(entry.version.clone()),
            None => self.card().steps.first().map(|s| s.since.to_string()),
        }
    }

    fn card(&self) -> selection::CardContent {
        card_content(
            self.store.state.last_seen_version.as_deref(),
            &self.store.state.seen,
        )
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
        // The send step's coach mark sits on the dock, so its send leaves the chat shut.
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

    /// The anchor's bounds as the shell painted them this frame; a change redraws the step.
    fn observe_anchor(
        &mut self,
        key: (TourPath, &'static str),
        anchor: Option<Bounds<Pixels>>,
        also: Option<Bounds<Pixels>>,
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

    /// The coach mark's measured size, which placing it needs.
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
        if let Some(run) = self.run.as_mut() {
            run.attempt += 1;
        }
        cx.notify();
    }

    /// Works out the active step against the shell, and starts its reveal and anchor search.
    fn frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Frame> {
        let tour = self.store.active().filter(|_| !self.suspended);
        let Some(tour) = tour else {
            self.run = None;
            return None;
        };
        let key = (tour.path, tour.step.id);
        if self.run.as_ref().is_none_or(|r| r.key != key) {
            self.run = Some(Run::new(key));
        }
        let nav = self.nav.read(cx);
        let project = tour_project(nav, &self.store, cx);
        let on_board = project.is_some()
            && nav.route.project_path() == project.as_deref()
            && nav.route.item().is_none();
        let server = matches!(self.connection.read(cx).status(), Link::Connected { .. });
        let lead_view = project.as_deref().and_then(|p| nav.lead_for(p, cx));
        let lead = lead_view.is_some();
        let lead_expanded = project
            .as_deref()
            .zip(lead_view.as_ref())
            .is_some_and(|(p, l)| nav.lead_expanded(p, l));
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
        // `useTaskWorkstream`: adopted whichever step shows, as a fast Lead can archive it unseen.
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
        // A done step stays where it was: the open step's click shows the panel, which would move
        // its mark from the tile to the Lead Engineer row under the Next it now offers.
        let frozen = (self.run.as_ref())
            .filter(|r| r.done || r.clicked)
            .and_then(|r| r.searching_for.as_ref())
            .map(|(_, target)| target.clone());
        let target = frozen.unwrap_or_else(|| {
            tour.step
                .anchor
                .and_then(|a| tracker_id(a, project.as_deref(), nav, cx))
        });
        let also_target = tour
            .step
            .also
            .as_ref()
            .and_then(|a| tracker_id(a.anchor, project.as_deref(), nav, cx));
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
            Some(Signal::LeadOpened) => run.clicked || (!started_on_board && on_board),
            Some(Signal::LeadMessageSent) => run.sent,
            Some(Signal::LeadExpanded) => run.saw_collapsed && lead_expanded,
            Some(Signal::AgentSpawned) => spawned.is_some(),
            Some(Signal::LeadAnswered) => task::lead_answered(
                run.asked,
                asking,
                tour_ws.as_deref(),
                listed.then_some(&workstreams[..]),
            ),
            Some(Signal::ProjectAdded | Signal::LeadPanelAdjusted) | None => false,
        };
        let done = run.done;
        let agent = task_agent.as_ref().map(|s| s.id.clone());
        let reveal = !blocked && (run.revealed != Some(run.attempt) || run.revealed_agent != agent);
        run.revealed = (!blocked).then_some(run.attempt);
        run.revealed_agent = agent;
        if let (true, Some(path)) = (reveal, project.clone()) {
            let nav = self.nav.clone();
            let workstream = tour_ws.clone();
            match tour.step.reveal {
                Reveal::ProjectBoard | Reveal::LeadExpanded => {
                    let expanded = tour.step.reveal == Reveal::LeadExpanded;
                    window.defer(cx, move |_, cx| {
                        nav.update(cx, |n, cx| n.reveal_lead(&path, expanded, cx))
                    });
                }
                Reveal::TourAgentTab => window.defer(cx, move |_, cx| {
                    nav.update(cx, |n, cx| {
                        reveal_agent(n, &path, task_agent, workstream, cx)
                    })
                }),
                Reveal::None => {}
            }
        }
        if let Some(id) = spawned
            .or(adopt)
            .filter(|id| self.store.state.tour_workstream_id.as_ref() != Some(id))
        {
            self.store.set_tour_workstream(id);
        }
        let wanted =
            (!blocked && tour.step.anchor.is_some()).then(|| (run.attempt, target.clone()));
        if run.searching_for != wanted {
            run.searching_for = wanted.clone();
            run.seen_once = false;
            run.anchor = wanted
                .as_ref()
                .map_or(Search::Missing, |_| Search::Searching);
            run._wait = wanted.map(|_| {
                cx.spawn(async move |this, cx| {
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
                })
            });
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
        let active = self.store.active().filter(|_| !self.suspended).map(|t| {
            let run = self.run.as_ref().filter(|r| r.key == (t.path, t.step.id));
            let nav = self.nav.read(cx);
            let project = tour_project(nav, &self.store, cx);
            let target = t
                .step
                .anchor
                .and_then(|a| tracker_id(a, project.as_deref(), nav, cx));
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
        let card = self.store.card_open.then(|| {
            let c = self.card();
            let first = c.steps.first().map(|s| s.since).unwrap_or_default();
            json!({
                "since": c.since,
                "replay": c.replay,
                "label": view::card_label(&c),
                "title": steps::card_intro(first).map_or("New in this version", |i| i.title),
                "rows": c.steps.iter().map(|s| json!({
                    "id": s.id,
                    "title": steps::card_title(s.id).unwrap_or(s.title),
                    "line": steps::card_line(s.id),
                    "icon": format!("{:?}", view::row_icon(s.id)),
                })).collect::<Vec<_>>(),
                "also": steps::also_new(first),
            })
        });
        json!({
            "firstRun": progress(&s.first_run),
            "whatsNew": progress(&s.whats_new),
            "lastSeenVersion": s.last_seen_version,
            "seen": s.seen,
            "projectPath": s.project_path,
            "tourWorkstreamId": s.tour_workstream_id,
            "taskSent": s.task_sent_at.is_some(),
            "cardOpen": self.store.card_open,
            "card": card,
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

fn status_name(status: Status) -> &'static str {
    match status {
        Status::New => "new",
        Status::Active => "active",
        Status::Paused => "paused",
        Status::Done => "done",
        Status::Skipped => "skipped",
    }
}

/// The project on screen, else the one the tour remembers, else the first.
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

/// The tracked element a step's anchor names, if this client draws it now.
fn tracker_id(anchor: Anchor, project: Option<&str>, nav: &Navigation, cx: &App) -> Option<String> {
    match anchor {
        Anchor::ProjectsAdd => Some("projects-add".into()),
        // The Lead Engineer row opens the Lead once the project's panel shows; until then its tile.
        Anchor::SidebarProject => project.map(|p| {
            match nav.route.project_path() == Some(p)
                && (nav.sidebar_width().is_some() || nav.drawer == Some(Drawer::Project))
            {
                true => format!("projects-lead:{p}"),
                false => format!("projects:{p}"),
            }
        }),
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
        Anchor::LeadDockHeader => Some(format!("{}-header", dock_prefix(nav, cx))),
        Anchor::LeadDockExpand => Some("lead-dock-expand".into()),
        Anchor::LeadDockRemote => Some(format!("{}-remote", dock_prefix(nav, cx))),
        Anchor::LeadPanelRunning => Some("lead-panel-running".into()),
        Anchor::LeadPanelHost => Some("lead-panel-host".into()),
        Anchor::LeadPanelEdge => Some("lead-panel-edge".into()),
    }
}

fn dock_prefix(nav: &Navigation, cx: &App) -> &'static str {
    if nav.lead_dock_open(cx) {
        "lead-dock-panel"
    } else {
        "lead-dock"
    }
}

/// `ProjectPage`'s `agent.tab`: a PTY agent's tab or a session's.
fn agent_tab(tab: &crate::tabs::tree::Tab) -> bool {
    let key = tab.spec.key.as_deref();
    match tab.spec.kind.as_str() {
        crate::features::terminal::TERMINAL => key.is_some_and(|k| k.starts_with("agent:")),
        crate::tabs::tree::SESSION => key.is_some(),
        _ => false,
    }
}

/// `reveal("tourAgentTab")`: the task agent's tab, else an agent tab in the task's workstream.
fn reveal_agent(
    nav: &mut Navigation,
    project: &str,
    agent: Option<Session>,
    workstream: Option<String>,
    cx: &mut Context<Navigation>,
) {
    if let Some(session) = agent {
        nav.go(Route::workstream(project, &session.workstream_id), cx);
        nav.select_listed_session(&session, cx);
        return;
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
        (None, Some(session)) => nav.select_listed_session(&session, cx),
        (None, None) => {}
    }
}

/// The step's body text with each `{chord:<id>}` replaced, and the replaced ranges.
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

/// `text` as literal runs and replaced chords, in order; a marker with no `}` stays literal.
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
