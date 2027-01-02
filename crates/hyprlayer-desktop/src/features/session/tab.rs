//! Sessions as `session` tabs (`tabs::kinds`): each tab builds its model and view once the
//! session's row is listed. A closed tab ends its session unless an agent spawned it.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EntityId, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Task, WeakEntity, Window, div,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{Harness, LeadView, PtyAgent, Session, SessionOrigin, SessionState, Stage};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::rpc::WorkstreamView;
use serde_json::{Value, json};

use gpui_component::button::Button;
use gpui_component::{Sizable as _, WindowExt as _};
use hyprlayer_client::error::AppError;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_ui::button::Variant;
use hyprlayer_ui::critter;
use hyprlayer_ui::dialog::{Size as DialogSize, confirm_footer as footer, sized};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::ask;
use super::composer::{Composer, ComposerEvent, Panel, ResolvedChatAgent};
use super::drafts::{self, Drafts};
use super::live;
use super::model::{SessionModel, SessionNotice, Watch};
use super::store;
use super::sync::TurnAuthor;
use super::tasks;
use super::tools::{detect_handoff_doc, naming};
use super::transcript::image_cache::{ImageCache, Shown};
use super::transcript::{Transcript, TranscriptEvent};
use super::view::SessionView;
use crate::connection::Connection;
use crate::error::UiError;
use crate::features::dashboard::fleet::pending_line;
use crate::features::goals::GoalRequest;
use crate::features::terminal::TERMINAL;
use crate::io::Io;
use crate::keymap::{
    SessionClear, SessionHistoryNext, SessionHistoryPrev, SessionScrollBottom,
    SessionScrollBottomIfEmpty, SessionScrollPageDown, SessionScrollPageUp, SessionScrollTop,
    SessionScrollTopIfEmpty, SessionStop, SessionTogglePlan, When,
};
use crate::navigation::HarnessTab;
use crate::navigation::Navigation;
use crate::navigation::toast::{Toast, Tone};
use crate::notifications::{self, By, Need};
use crate::notify::{About, Ask};
use crate::query::Query;
use crate::tabs::kinds::{self, Change, TabKind, TabPlace, TabUpdate};
use crate::tabs::tree::Picks;
use crate::tabs::tree::TabSpec;
use crate::tabs::tree::{AttachedDoc, HANDOFF, LEAD_CHAT, PAST_LEAD};

type Sessions = Entity<Query<(), Vec<ActiveSession>>>;
type Workstreams = Entity<Query<(), Vec<WorkstreamView>>>;
type Leads = Entity<Query<(), Vec<LeadView>>>;

struct Shared {
    connection: Entity<Connection>,
    io: Io,
    sessions: Sessions,
    workstreams: Workstreams,
    watch: Entity<Watch>,
    drafts: Entity<Drafts>,
    navigation: WeakEntity<Navigation>,
    leads: Leads,
}

pub struct SessionTabs(Rc<Shared>);

impl SessionTabs {
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        sessions: Sessions,
        workstreams: Workstreams,
        watch: Entity<Watch>,
        drafts: Entity<Drafts>,
        navigation: WeakEntity<Navigation>,
        leads: Leads,
    ) -> Self {
        Self(Rc::new(Shared {
            connection,
            io,
            sessions,
            workstreams,
            watch,
            drafts,
            navigation,
            leads,
        }))
    }
}

impl TabKind for SessionTabs {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let fallback = kinds::placeholder(&place.spec.title, cx);
        let shared = self.0.clone();
        cx.new(|cx| SessionTab::new(shared, place.clone(), fallback, window, cx))
            .into()
    }

    fn close(&self, place: &TabPlace, view: Option<&AnyView>, archived: bool, cx: &mut App) {
        let Some(id) = place.spec.key.clone() else {
            // Tab ids are reused, so an unstarted tab's draft would reach the next one.
            let target = self.0.connection.read(cx).target().name();
            let key = drafts::key(&target, &drafts::tab(&place.workstream, place.tab));
            return self.0.drafts.update(cx, |d, _| d.set(&key, ""));
        };
        // A tab the shell restored but never showed has no view; its spec kept what it learned
        // (`agentTabsSeen`), and the row names it while the list is current.
        let origin = (view
            .and_then(SessionTab::of)
            .and_then(|tab| tab.read(cx).origin))
        .or(place.spec.origin)
        .or_else(|| self.0.row(&id, cx).map(|r| r.session.origin));
        // Its sends stay saved, as `dropSession` leaves `keepUnsent`'s copy, for the next open.
        match Leave::of(origin, place.spec.adopted, archived) {
            Leave::Detach => self.0.withdraw_relays(id, cx),
            leave => self.0.end(id, leave == Leave::Archive, cx),
        }
        // The server stops counting this client a viewer of it.
        self.0.watch.update(cx, |w, _| w.schedule());
    }

    fn working(&self, view: &AnyView, cx: &App) -> bool {
        SessionTab::of(view).is_some_and(|tab| {
            let tab = tab.read(cx);
            let entry = tab.model.as_ref().and_then(|m| m.read(cx).entry());
            tab.origin != Some(SessionOrigin::Agent)
                && entry.is_some_and(|e| store::is_working(&e.view))
        })
    }

    /// While a started session's model is built the shell keeps focus; `build` focuses after.
    fn focus(&self, view: &AnyView, window: &mut Window, cx: &mut App) -> bool {
        let Some(tab) = SessionTab::of(view).filter(|tab| tab.read(cx).composer(cx).is_some())
        else {
            return false;
        };
        // WHY: the frame being built draws with this focus; what waits for the frame may read the shell.
        let shown = tab.read(cx);
        let asked = shown.session_id().is_some_and(|id| ask::wanted(id, cx));
        if let Some(composer) = shown.composer(cx).filter(|_| !asked) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
        window.defer(cx, move |window, cx| {
            tab.update(cx, |t, cx| t.attend(window, cx))
        });
        true
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        let Some(tab) = SessionTab::of(view).map(|tab| tab.read(cx)) else {
            return Value::Null;
        };
        match &tab.pending {
            Some(composer) => json!({ "unstarted": true, "composer": composer.read(cx).dump(cx) }),
            None => tab.dump(cx),
        }
    }
}

/// What closing a tab does to its session: `endOrDetach`, and `archiveShellNow` for `tab.archive`.
/// An adopted tab's session was already running, so only an archive ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leave {
    /// An agent spawned it, so it runs for every desktop; its sends wait for its next tab.
    Detach,
    End,
    /// Ends it and marks it archived.
    Archive,
}

impl Leave {
    fn of(origin: Option<SessionOrigin>, adopted: bool, archived: bool) -> Self {
        match (origin, adopted, archived) {
            (Some(SessionOrigin::Agent), _, _) => Self::Detach,
            (_, _, true) => Self::Archive,
            (_, true, false) => Self::Detach,
            // An origin nothing has named may be an agent's, and ending another desktop's
            // session is the worse miss.
            (None, false, false) => Self::Detach,
            (Some(_), false, false) => Self::End,
        }
    }
}

const CLEAR_ANSWER: Duration = Duration::from_secs(15);
const OLD_CHAT_SETTLES: Duration = Duration::from_secs(5);
const UNANSWERED: &str =
    "The server hasn't answered, so this chat may not be cleared. No message was sent.";

/// Matches `archiveStoppedSession`'s wait for a killed harness's exit.
const BUSY_RETRY: Duration = Duration::from_millis(250);
const BUSY_RETRY_LIMIT: Duration = Duration::from_secs(10);

impl Shared {
    fn row(&self, id: &str, cx: &App) -> Option<ActiveSession> {
        let rows = self.sessions.read(cx).current(cx)?;
        rows.iter().find(|a| a.session.id == id).cloned()
    }

    /// `endSession`, then for an archive `archiveStoppedSession`.
    fn end(&self, id: String, archive: bool, cx: &App) {
        let Some(client) = self.connection.read(cx).client() else {
            log::warn!("could not end {id}: not connected");
            return;
        };
        self.io.handle().spawn(async move {
            match client.kill_session(id.clone()).await {
                // Not live: nothing to end.
                Err(e) if e.code == "session_not_found" => {}
                Err(e) => log::warn!("ending {id} failed: {}", e.message),
                Ok(()) => {}
            }
            if archive {
                archive_stopped(&client, &id).await;
            }
        });
    }

    /// A detached child runs on unseen, so its spawner stops waiting on the user for its asks.
    fn withdraw_relays(&self, id: String, cx: &App) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        if !client.server_features().withdraw_relays {
            return;
        }
        self.io.handle().spawn(async move {
            // server-compat: gated on withdraw_relays
            if let Err(e) = client.withdraw_session_relays(id.clone()).await {
                log::warn!("withdrawing {id}'s relayed asks failed: {}", e.message);
            }
        });
    }
}

/// The server refuses to archive a session until its killed harness has exited.
async fn archive_stopped(client: &RpcClient, id: &str) {
    let mut waited = Duration::ZERO;
    loop {
        match client.set_session_archived(id.to_string(), true).await {
            Err(e) if e.code == "session_busy" && waited < BUSY_RETRY_LIMIT => {
                tokio::time::sleep(BUSY_RETRY).await;
                waited += BUSY_RETRY;
            }
            Err(e) => return log::warn!("archiving {id} failed: {}", e.message),
            Ok(()) => return,
        }
    }
}

type AfterClear = Box<dyn FnOnce(&mut SessionTab, &mut Window, &mut Context<SessionTab>)>;

#[derive(Clone)]
pub struct LeadAtClear {
    pub view: LeadView,
    pub last_active: Option<f64>,
}

struct Clearing {
    lead: String,
    shown: Option<LeadAtClear>,
    cleared: bool,
    overdue: bool,
    focus: bool,
    then: AfterClear,
}

struct Restoring {
    id: String,
    recheck: bool,
    _task: Task<()>,
}

pub struct SessionTab {
    shared: Rc<Shared>,
    place: TabPlace,
    fallback: AnyView,
    /// A click inside the tab lands here, so it stays in the `Session` key context.
    focus: FocusHandle,
    /// Known once the session's row is listed.
    origin: Option<SessionOrigin>,
    session: Option<Session>,
    active_agent: Option<ResolvedChatAgent>,
    model: Option<Entity<SessionModel>>,
    pub view: Option<Entity<SessionView>>,
    /// A tab with no session yet: its composer, whose first send starts one and which the
    /// session's view then keeps.
    pending: Option<Entity<Composer>>,
    /// The log read for a session the live list no longer holds.
    restoring: Option<Restoring>,
    /// The handoff this tab last asked to attach, so a re-render doesn't ask again.
    attached: Option<String>,
    replaced: bool,
    clearing: Option<Clearing>,
    asked: Option<(String, FocusHandle)>,
    _composer: Vec<Subscription>,
    _sessions: Subscription,
    _workstreams: Subscription,
    _leads: Subscription,
    _model: Vec<Subscription>,
}

impl SessionTab {
    fn new(
        shared: Rc<Shared>,
        place: TabPlace,
        fallback: AnyView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sessions = cx.observe_in(&shared.sessions, window, |this, _, window, cx| {
            if let Some(row) = this
                .place
                .spec
                .key
                .as_deref()
                .and_then(|id| this.shared.row(id, cx))
            {
                this.hold(row.session, cx);
            }
            this.build(this.shown(cx), window, cx);
            this.leave_old_seat(window, cx);
            cx.defer_in(window, Self::follow_seat);
        });
        let workstreams = cx.observe_in(&shared.workstreams, window, |this, _, window, cx| {
            this.build(this.shown(cx), window, cx);
            cx.defer_in(window, Self::follow_seat);
        });
        let leads = cx.observe_in(&shared.leads, window, |this, _, window, cx| {
            this.settle_clear(window, cx);
            this.leave_old_seat(window, cx);
            cx.defer_in(window, Self::follow_seat);
            let replaced = this.is_replaced(cx);
            if this.replaced != replaced {
                this.replaced = replaced;
                this.mark_replaced(cx);
                cx.notify();
            }
        });
        let mut this = Self {
            shared,
            place,
            fallback,
            focus: cx.focus_handle(),
            origin: None,
            session: None,
            active_agent: None,
            model: None,
            view: None,
            pending: None,
            restoring: None,
            attached: None,
            replaced: false,
            clearing: None,
            asked: None,
            _composer: Vec::new(),
            _sessions: sessions,
            _workstreams: workstreams,
            _leads: leads,
            _model: Vec::new(),
        };
        this.replaced = this.is_replaced(cx);
        this.build(!this.in_panel(), window, cx);
        cx.defer_in(window, Self::follow_seat);
        this
    }

    pub fn of(view: &AnyView) -> Option<Entity<Self>> {
        view.clone().downcast::<Self>().ok()
    }

    pub fn model(&self) -> Option<&Entity<SessionModel>> {
        self.model.as_ref()
    }

    pub fn session_id(&self) -> Option<&str> {
        self.place.spec.key.as_deref()
    }

    pub fn session_row(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    pub fn active_agent(&self) -> Option<&ResolvedChatAgent> {
        self.active_agent.as_ref()
    }

    fn is_replaced(&self, cx: &App) -> bool {
        let leads = self.shared.leads.read(cx).last();
        (self.session_id().zip(leads))
            .is_some_and(|(id, leads)| leads.iter().any(|l| l.replaced.iter().any(|r| r == id)))
    }

    fn mark_replaced(&self, cx: &mut App) {
        let replaced = self.replaced || self.clearing.is_some();
        if let Some(view) = &self.view {
            let transcript = view.read(cx).transcript.clone();
            transcript.update(cx, |t, cx| t.set_replaced(replaced, cx));
        }
    }

    pub fn lead_at_clear(&self) -> Option<&LeadAtClear> {
        self.clearing.as_ref()?.shown.as_ref()
    }

    fn replaced_notice(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let (nav, workstream) = (
            self.shared.navigation.clone(),
            self.place.workstream.clone(),
        );
        let open = Button::new("lead-replaced:open")
            .label("Open current Lead")
            .small()
            .on_click(move |_, _, cx| {
                if let Some(nav) = nav.upgrade() {
                    nav.update(cx, |nav, cx| nav.show_lead(&workstream, None, cx));
                }
            });
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(12.))
            .px(zpx(16.))
            .py(zpx(8.))
            .border_b_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child("A newer Lead replaced this one. Messages you send here go to it.")
            .child(tracked("lead-replaced:open", open))
            .into_any_element()
    }

    pub fn workstream(&self) -> &str {
        &self.place.workstream
    }

    pub fn project_path(&self) -> &str {
        &self.place.project
    }

    /// The status bar's picks for this tab.
    pub fn picks(&self) -> &Picks {
        &self.place.spec.picks
    }

    /// Kept on the tab's spec, so a relaunch starts on them.
    pub fn set_picks(&mut self, picks: Picks, cx: &mut App) {
        let new_harness = picks.harness;
        let harness_changed = self.place.spec.picks.harness != new_harness;
        self.place.spec.picks = picks.clone();
        let update = TabUpdate {
            picks: Some(picks),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| {
                c.on_picks_changed(new_harness, harness_changed, cx)
            });
        }
    }

    fn hold(&mut self, row: Session, cx: &mut App) {
        let mut picks = self.place.spec.picks.clone();
        let started_elsewhere = picks.harness.is_none() && !self.place.spec.restored;
        if started_elsewhere {
            picks.harness = Some(row.harness);
            picks.chat_permission = row.requested_permission_mode;
        }
        let model_moved = (self.session.as_ref()).is_none_or(|held| held.model != row.model);
        if model_moved && row.harness == Harness::Opencode && picks.model(row.harness).is_some() {
            picks.set_model(row.harness, row.model.clone());
        }
        if picks != self.place.spec.picks {
            self.set_picks(picks, cx);
        }
        if let Some(view) = &self.view {
            let composer = view.read(cx).composer.clone();
            let transcript = view.read(cx).transcript.clone();
            composer.update(cx, |c, cx| c.set_session(&row, cx));
            transcript.update(cx, |t, cx| t.set_agent_name(row.agent_name.clone(), cx));
        }
        self.session = Some(row);
    }

    /// Kept on the tab's spec, so a relaunch opens its composer in it.
    fn set_mode(&mut self, mode: Stage, cx: &mut App) {
        self.place.spec.mode = Some(mode);
        let update = TabUpdate {
            mode: Some(mode),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
    }

    /// The started session's transcript; the plan aside jumps to a row through it.
    pub fn transcript(&self, cx: &App) -> Option<Entity<Transcript>> {
        (self.view.as_ref()).map(|v| v.read(cx).transcript.clone())
    }

    /// The session's composer, or an unstarted tab's.
    pub fn composer(&self, cx: &App) -> Option<Entity<Composer>> {
        (self.view.as_ref())
            .map(|v| v.read(cx).composer.clone())
            .or_else(|| self.pending.clone())
    }

    fn follow(&mut self, composer: &Entity<Composer>, window: &mut Window, cx: &mut Context<Self>) {
        let (nav, ws) = (
            self.shared.navigation.clone(),
            self.place.workstream.clone(),
        );
        let (tab, dismissed, default_dismissed) = (
            self.place.tab,
            self.place.spec.handoff_nudge_dismissed,
            self.place.spec.default_agent_dismissed,
        );
        let seed_agent = self.place.spec.seed_agent.take();
        if seed_agent.is_some() {
            let update = TabUpdate {
                default_agent_dismissed: Some(true),
                seed_agent: Some(None),
                ..Default::default()
            };
            kinds::update(&self.place, update, cx);
        }
        let panel = match self.place.tab {
            LEAD_CHAT => Some(Panel::Current),
            PAST_LEAD => Some(Panel::Past),
            _ => None,
        };
        composer.update(cx, |c, cx| {
            c.set_docs(Rc::new(move |stage: Stage, cx: &App| {
                (nav.upgrade())
                    .map(|n| n.read(cx).tab_docs(&ws, tab, stage))
                    .unwrap_or_default()
            }));
            c.set_nudge_dismissed(dismissed, cx);
            c.set_default_agent_dismissed(default_dismissed);
            c.set_panel(panel, window, cx);
            if let Some(seed) = seed_agent {
                c.seed_agent(seed.key, seed.name, window, cx);
            }
        });
        self.active_agent = composer.read(cx).active_agent(cx);
        // Its mode badges the tab's pill, which the shell paints, so Mode emits a notify.
        self._composer = vec![cx.subscribe_in(
            composer,
            window,
            |this, composer, event, window, cx| match event {
                ComposerEvent::Started(row, stream) => {
                    this.started(row, stream.borrow_mut().take(), window, cx)
                }
                ComposerEvent::Mode(stage) => {
                    this.set_mode(*stage, cx);
                    cx.notify();
                }
                ComposerEvent::Goal(start) => {
                    let mut start = start.clone();
                    start.from_tab = Some(this.place.tab);
                    let spec = GoalRequest::Start(start).tab();
                    kinds::request(&this.place, Change::Open(spec), cx);
                }
                ComposerEvent::NotStarted => cx.defer_in(window, Self::follow_seat),
                ComposerEvent::Clear => this.clear(window, cx),
                ComposerEvent::Library => {
                    super::cards::open_library_docs(composer.clone(), &this.place, window, cx)
                }
                ComposerEvent::OpenDoc(path) => this.open_doc(path, window, cx),
                ComposerEvent::DetachDoc(path) => {
                    kinds::request(&this.place, Change::DetachDoc(path.clone()), cx)
                }
                ComposerEvent::TurnEnded(at) => this.turn_ended(composer, *at, window, cx),
                ComposerEvent::DismissNudge => this.dismiss_nudge(cx),
                ComposerEvent::ClearAndResume => this.clear_and_resume(window, cx),
                ComposerEvent::Menu(menu) => {
                    if let Some(nav) = this.shared.navigation.upgrade() {
                        let controls = nav.read(cx).session_controls.clone();
                        controls.update(cx, |c, cx| c.open_menu(*menu, cx));
                    }
                }
                // The pick reads this tab, so it runs once this update ends.
                ComposerEvent::Pick(pick) => {
                    if let Some(nav) = this.shared.navigation.upgrade() {
                        let controls = nav.read(cx).session_controls.clone();
                        let pick = pick.clone();
                        window.defer(cx, move |window, cx| {
                            controls.update(cx, |c, cx| c.pick_focused(pick, window, cx));
                        });
                    }
                }
                ComposerEvent::AgentChanged(agent) => {
                    this.active_agent = agent.clone();
                    if let Some(nav) = this.shared.navigation.upgrade() {
                        let controls = nav.read(cx).session_controls.clone();
                        controls.update(cx, |_, cx| cx.notify());
                        nav.update(cx, |n, cx| {
                            n.tabs_rev += 1;
                            cx.notify();
                        });
                    }
                    cx.notify();
                }
                ComposerEvent::DismissDefaultAgent => {
                    this.place.spec.default_agent_dismissed = true;
                    let update = TabUpdate {
                        default_agent_dismissed: Some(true),
                        ..Default::default()
                    };
                    kinds::update(&this.place, update, cx);
                }
                ComposerEvent::EditAgents => {
                    if let Some(nav) = this.shared.navigation.upgrade() {
                        let project = Some(this.place.project.clone());
                        nav.update(cx, |n, cx| {
                            n.open_workshop(crate::features::workshop::Section::Agents, project, cx)
                        });
                    }
                }
                ComposerEvent::Sent | ComposerEvent::JumpTo(_) | ComposerEvent::ShowAsk(_) => {}
            },
        )];
    }

    fn goal_running(&self, cx: &App) -> bool {
        (self.view.as_ref()).is_some_and(|view| view.read(cx).transcript.read(cx).goal_running(cx))
    }

    /// `recapIfAway`: only a turn that ended out of view, and not one of a running goal's.
    fn turn_ended(
        &self,
        composer: &Entity<Composer>,
        ended_at: f64,
        window: &Window,
        cx: &mut App,
    ) {
        let (ws, tab) = (&self.place.workstream, self.place.tab);
        let shown = window.is_window_active()
            && (self.shared.navigation.upgrade())
                .is_some_and(|nav| nav.read(cx).shows(ws, tab, cx));
        if !shown && !self.goal_running(cx) {
            composer.update(cx, |c, cx| c.recap(ended_at, cx));
        }
    }

    /// `openDoc`: a chip opens the Library at its doc, with the shown project to go back to.
    /// A plan's approval is the aside's Plan panel, not this doc.
    fn open_doc(&self, path: &str, window: &mut Window, cx: &mut App) {
        let Some(nav) = self.shared.navigation.upgrade() else {
            return;
        };
        let from = nav.read(cx).route.project_path().map(str::to_string);
        let path = path.to_string();
        nav.update(cx, |n, cx| n.show_doc(path, from, window, cx));
    }

    /// `handleClear`: a live session asks first; the tab then starts over with the same composer.
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.place.tab == PAST_LEAD {
            return;
        }
        if let (Some(_), Err(e)) = (self.lead_id(cx), self.clears_leads(cx)) {
            return self.fail(&e, cx);
        }
        let live = (self.model.as_ref())
            .and_then(|m| m.read(cx).entry())
            .is_some_and(|e| e.live && !is_terminal(e.view.state));
        if !live {
            return self.start_over(|_, _, _| {}, window, cx);
        }
        let handoff = self.composer(cx).and_then(|c| c.read(cx).handoff_doc(cx));
        let (id, message) = match handoff {
            Some(_) => (
                "clear-context:handoff",
                "Clear this conversation and start fresh? The captured handoff doc will attach to the next session in this tab.",
            ),
            None => (
                "clear-context:message",
                "Clear this conversation and start fresh? The current session ends and its context is discarded.",
            ),
        };
        let tab = cx.entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let confirm = {
                let tab = tab.clone();
                move |window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    tab.update(cx, |t, cx| t.start_over(|_, _, _| {}, window, cx));
                }
            };
            sized(dialog, DialogSize::Md, window)
                .title("Clear context?")
                .child(tracked(
                    id,
                    div()
                        .relative()
                        .typed(Type::Body)
                        .text_color(tokens(cx).ink_dim)
                        .child(message),
                ))
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "clear-context-confirm",
                    "Clear",
                    Variant::Danger,
                    confirm,
                    cx,
                ))
        });
    }

    /// `handleClearAndResume`: no confirm, and an empty draft becomes `/resume_handoff`.
    fn clear_and_resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resume = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(composer) = this.composer(cx) {
                composer.update(cx, |c, cx| {
                    if c.text(cx).trim().is_empty() {
                        c.set_draft("/resume_handoff", window, cx);
                    }
                });
            }
        };
        self.start_over(resume, window, cx);
    }

    // WHY: reset before the list of Leads shows the clear, the dock would open the old chat again.
    fn start_over(
        &mut self,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(lead) = self.lead_id(cx) else {
            self.reset(true, true, window, cx);
            return then(self, window, cx);
        };
        if self.clearing.is_some() {
            return;
        }
        let client = match self.clears_leads(cx) {
            Ok(client) => client,
            Err(e) => return self.fail(&e, cx),
        };
        self.hold_for(lead.clone(), true, then, cx);
        let reply = (self.shared.io).spawn(async move {
            // server-compat: gated on lead_clear
            tokio::time::timeout(CLEAR_ANSWER, client.clear_lead(lead)).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let reply = reply.await;
            let _ = this.update_in(cx, |this, window, cx| match reply {
                Ok(Ok(Ok(()))) => {
                    this.shared.leads.update(cx, |q, cx| q.invalidate(cx));
                    this.cleared(window, cx);
                }
                Ok(Ok(Err(e))) => this.clear_failed(e.into(), cx),
                Ok(Err(_)) | Err(_) => this.clear_failed(UiError::local(UNANSWERED), cx),
            });
        })
        .detach();
    }

    fn hold_for(
        &mut self,
        lead: String,
        focus: bool,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        // WHY: the seat empties before the old chat goes, and the header changes only with the chat.
        let shown = self
            .lead_here(cx)
            .filter(|_| focus)
            .map(|view| LeadAtClear {
                view: view.clone(),
                last_active: (self.model.as_ref().and_then(|m| m.read(cx).entry()))
                    .filter(|e| !store::is_working(&e.view))
                    .and_then(|_| self.shared.row(&lead, cx)?.session.last_active_at),
            });
        self.clearing = Some(Clearing {
            lead,
            shown,
            cleared: false,
            overdue: false,
            focus,
            then: Box::new(then),
        });
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| c.hold(cx));
        }
        self.mark_replaced(cx);
    }

    fn cleared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clearing) = &mut self.clearing else {
            return;
        };
        clearing.cleared = true;
        let lead = clearing.lead.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(OLD_CHAT_SETTLES).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(clearing) = this.clearing.as_mut().filter(|c| c.lead == lead) {
                    clearing.overdue = true;
                    this.settle_clear(window, cx);
                }
            });
        })
        .detach();
        self.settle_clear(window, cx);
    }

    fn clear_failed(&mut self, error: UiError, cx: &mut Context<Self>) {
        self.clearing = None;
        self.mark_replaced(cx);
        match self.composer(cx) {
            Some(composer) => composer.update(cx, |c, cx| c.release_unsent(error, cx)),
            None => self.fail(&error, cx),
        }
    }

    fn lead_id(&self, cx: &App) -> Option<String> {
        (self.model.as_ref())
            .filter(|m| m.read(cx).is_lead())
            .and(self.place.spec.key.clone())
    }

    fn clears_leads(&self, cx: &App) -> Result<Arc<RpcClient>, UiError> {
        let client =
            (self.shared.connection.read(cx).client()).ok_or_else(UiError::disconnected)?;
        match client.server_features().lead_clear {
            true => Ok(client),
            false => Err(AppError::server_unavailable_with(
                "This Hyprlayer server can't clear the Lead's chat.",
                "Update it from the Hyprlayer server panel.",
            )
            .into()),
        }
    }

    fn fail(&self, error: &UiError, cx: &mut Context<Self>) {
        let Some(nav) = self.shared.navigation.upgrade() else {
            return;
        };
        let error = error.clone();
        cx.defer(move |cx| nav.update(cx, |n, cx| n.fail(&error, cx)));
    }

    fn lead_here<'a>(&self, cx: &'a App) -> Option<&'a LeadView> {
        (self.shared.leads.read(cx).current(cx)?.iter())
            .find(|l| l.workstream_id.as_ref() == Some(&self.place.workstream))
    }

    // WHY: the Leads list hears of a new Lead after its send is answered, and the dock would close until then.
    fn seat(&self, id: &str, cx: &mut Context<Self>) {
        let Some(mut leads) = self.shared.leads.read(cx).current(cx).cloned() else {
            return;
        };
        (leads.iter_mut())
            .filter(|l| l.workstream_id.as_ref() == Some(&self.place.workstream))
            .for_each(|l| {
                let left = l.session_id.replace(id.to_string());
                l.replaced.retain(|r| r != id);
                l.replaced.extend(left.filter(|left| left != id));
            });
        self.shared.leads.update(cx, |q, cx| q.set(leads, cx));
    }

    fn leave_old_seat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self
            .place
            .spec
            .key
            .clone()
            .filter(|_| self.clearing.is_none());
        let Some((id, lead)) = key.zip(self.lead_here(cx)) else {
            return;
        };
        // WHY: a read that began before this Lead sat still names the last one, so only an ended chat goes by the seat.
        let ended = (self.model.as_ref().and_then(|m| m.read(cx).entry()))
            .is_some_and(|e| is_terminal(e.view.state));
        let left = lead.replaced.contains(&id) || (ended && lead.session_id.is_some());
        if self.leads() && lead.session_id.as_ref() != Some(&id) && left {
            self.hold_for(id, false, |_, _, _| {}, cx);
            self.cleared(window, cx);
        }
    }

    pub fn leads(&self) -> bool {
        self.place.tab == LEAD_CHAT
    }

    fn in_panel(&self) -> bool {
        matches!(self.place.tab, LEAD_CHAT | PAST_LEAD)
    }

    pub fn emptied_lead(&self) -> bool {
        self.leads() && self.place.spec.key.is_none()
    }

    fn seat_to_follow(&self, cx: &App) -> Option<String> {
        let composer = self.pending.as_ref()?.read(cx);
        let ready = self.emptied_lead() && self.clearing.is_none() && !composer.waiting();
        self.lead_here(cx).filter(|_| ready)?.session_id.clone()
    }

    fn follow_seat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.seat_to_follow(cx) else {
            return;
        };
        if let Some(row) = self.shared.row(&id, cx) {
            return self.open_seat(row, window, cx);
        }
        self.read_ended(id, window, cx, |this, row, window, cx| {
            let matches = this.seat_to_follow(cx).as_ref() == Some(&row.session.id);
            if matches {
                this.open_seat(row, window, cx);
            }
            matches
        });
    }

    fn open_seat(&mut self, row: ActiveSession, window: &mut Window, cx: &mut Context<Self>) {
        self.place.spec.adopted = true;
        let update = TabUpdate {
            adopted: Some(true),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
        if let Some(composer) = &self.pending {
            composer.update(cx, |c, cx| c.keep_docs(cx));
            kinds::request(&self.place, Change::DropDocs(HANDOFF), cx);
        }
        self.bind(&row, None, false, window, cx);
    }

    fn settle_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let leads = self.shared.leads.read(cx).current(cx);
        let settled = (self.model.as_ref()).is_none_or(|m| m.read(cx).settled());
        let done = self.clearing.take_if(|clearing| {
            clearing.cleared
                && (settled || clearing.overdue)
                && leads.is_some_and(|leads| {
                    (leads.iter()).all(|l| l.session_id.as_ref() != Some(&clearing.lead))
                })
        });
        let Some(clearing) = done else {
            return;
        };
        self.take_unsent(window, cx);
        // WHY: the server ends a cleared Lead itself.
        self.reset(false, false, window, cx);
        self.build(false, window, cx);
        (clearing.then)(self, window, cx);
        let Some(composer) = self.composer(cx) else {
            return;
        };
        if clearing.focus {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
        // WHY: a send reads this tab's picks, so it waits for this update to end.
        let tab = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            composer.update(cx, |c, cx| c.release(window, cx));
            let _ = tab.update(cx, |t, cx| t.follow_seat(window, cx));
        });
    }

    fn take_unsent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((model, composer)) = self.model.clone().zip(self.composer(cx)) else {
            return;
        };
        let unsent = model.read(cx).unsent();
        if composer.update(cx, |c, cx| c.take_over(unsent, window, cx)) {
            model.update(cx, |m, cx| m.forget_unsent(cx));
        }
    }

    pub fn is_clearing(&self, lead: &LeadView) -> bool {
        let id = self.session_id();
        let replaced = id.is_some_and(|id| lead.replaced.iter().any(|r| r == id));
        self.clearing.is_some() || (self.leads() && replaced)
    }

    // WHY: `holds_draft` reads the tab's docs from `Navigation`, which can't be read while it updates.
    pub fn holds_typed(&self, cx: &App) -> bool {
        self.composer(cx).is_none_or(|c| c.read(cx).holds_typed(cx))
    }

    pub fn holds_draft(&self, cx: &App) -> bool {
        self.composer(cx)
            .is_none_or(|c| c.read(cx).holds_unsent(cx))
    }

    /// `onAttachHandoffDoc`: the newest handoff the session wrote joins the tab's docs, unless
    /// the tab dismissed it.
    fn attach_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(nav) = self.shared.navigation.upgrade() else {
            return;
        };
        let Some(entry) = self.model.as_ref().and_then(|m| m.read(cx).entry()) else {
            return;
        };
        let (ws, tab) = (&self.place.workstream, self.place.tab);
        let Some(spec) = nav.read(cx).tab_spec(ws, tab) else {
            return;
        };
        let dismissed: HashSet<String> = spec.dismissed_docs.iter().cloned().collect();
        let written = super::written::of(&entry.workstream_id, cx);
        let path = detect_handoff_doc(&entry.view.items, written, &dismissed)
            .filter(|p| !spec.docs.iter().any(|d| &d.path == p))
            .filter(|p| self.attached.as_ref() != Some(p));
        if let Some(path) = path {
            self.attached = Some(path.clone());
            let doc = AttachedDoc {
                path,
                role: HANDOFF.into(),
            };
            kinds::request(&self.place, Change::AttachDoc(doc), cx);
        }
    }

    pub fn clear_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view.is_some() {
            // WHY: the shell calls this while it updates `Navigation`, which a clear reads.
            cx.defer_in(window, Self::clear);
        }
    }

    fn on_clear(&mut self, _: &SessionClear, window: &mut Window, cx: &mut Context<Self>) {
        self.clear(window, cx);
    }

    fn reset(&mut self, focus: bool, end: bool, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self
            .shared
            .navigation
            .upgrade()
            .map(|n| n.read(cx).session_controls.clone());
        if let (Some(_), Some(controls)) = (self.place.spec.key.as_deref(), controls.as_ref()) {
            let stage = self
                .composer(cx)
                .map(|c| c.read(cx).stage())
                .or(self.place.spec.mode)
                .unwrap_or(Stage::General);
            let picks = controls.read(cx).carried_picks(self, stage, cx);
            self.set_picks(picks, cx);
        }
        if let Some(id) = self.place.spec.key.take().filter(|_| end) {
            self.shared.end(id, false, cx);
        }
        self.place.spec.adopted = false;
        kinds::request(&self.place, Change::Unbind, cx);
        let draft = drafts::tab(&self.place.workstream, self.place.tab);
        let composer = self.view.take().map(|v| v.read(cx).composer.clone());
        self.session = None;
        self.active_agent = None;
        self.model = None;
        self.restoring = None;
        self._model.clear();
        self.shared.watch.update(cx, |w, _| w.schedule());
        if let Some(composer) = composer {
            composer.update(cx, |c, cx| c.detach(&draft, window, cx));
            self.active_agent = composer.read(cx).active_agent(cx);
            if let Some(controls) = controls {
                let weak = cx.weak_entity();
                controls.update(cx, |c, cx| c.wire_launch_for(weak, &composer, cx));
            }
            self.follow(&composer, window, cx);
            if focus {
                composer.update(cx, |c, cx| c.focus(window, cx));
            }
            self.pending = Some(composer);
        }
        cx.notify();
    }

    /// `onRewind`'s draft, set after a reset so it is saved under the unstarted tab's key.
    fn rewound(&mut self, text: &str, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        let old_agent = first
            .then(|| {
                self.session.as_ref().and_then(|s| {
                    let key = s.agent_key.clone()?;
                    let name = s.agent_name.clone().unwrap_or_else(|| key.clone());
                    Some((key, name))
                })
            })
            .flatten();
        let set = |this: &mut Self, text: &str, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(composer) = this.composer(cx) {
                composer.update(cx, |c, cx| {
                    c.set_draft(text, window, cx);
                    c.keep_draft(cx);
                });
            }
        };
        match first {
            true if self.lead_id(cx).is_none() || self.clears_leads(cx).is_err() => {
                self.reset(true, true, window, cx);
                if let Some(composer) = self.composer(cx) {
                    composer.update(cx, |c, cx| {
                        c.restore_first_message(&text, old_agent.clone(), window, cx);
                    });
                }
            }
            true => self.start_over(
                move |this, window, cx| {
                    let kept = this.composer(cx).map(|c| c.read(cx).text(cx));
                    let text =
                        drafts::ahead_of([text.as_str()], kept.as_deref().unwrap_or_default());
                    set(this, &text, window, cx);
                },
                window,
                cx,
            ),
            false => {
                if let Some(composer) = self.composer(cx) {
                    composer.update(cx, |c, cx| {
                        c.restore_running_draft(&text, window, cx);
                    });
                }
            }
        }
    }

    /// An unstarted tab's composer, once its workstream is listed.
    fn pend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.view.is_some() {
            return;
        }
        let Some(workstream) = (self.shared.workstreams.read(cx).current(cx))
            .and_then(|list| list.iter().find(|w| w.item.id == self.place.workstream))
            .map(|w| w.item.clone())
        else {
            return;
        };
        let draft = drafts::tab(&self.place.workstream, self.place.tab);
        let s = &self.shared;
        let (connection, io, drafts) = (s.connection.clone(), s.io.clone(), s.drafts.clone());
        let stage = self.place.spec.mode.unwrap_or(Stage::General);
        let composer = cx.new(|cx| {
            Composer::new(
                None, stage, &draft, workstream, connection, io, drafts, window, cx,
            )
        });
        self.follow(&composer, window, cx);
        // `requestComposerFocus`: the shell took focus while the workstreams were still listing.
        let (nav, ws, tab) = (
            self.shared.navigation.clone(),
            self.place.workstream.clone(),
            self.place.tab,
        );
        let focus = composer.clone();
        window.defer(cx, move |window, cx| {
            // The focused pane's tab only: a split's other unstarted tab must not take it.
            let focused = nav.upgrade().is_some_and(|n| {
                (n.read(cx).current_tabs())
                    .filter(|(shown, _)| *shown == ws)
                    .and_then(|(_, tabs)| tabs.active_tab())
                    .is_some_and(|t| t.id == tab)
            });
            if focused {
                focus.update(cx, |c, cx| c.focus(window, cx));
            }
        });
        self.watch_images(composer.entity_id(), cx);
        self.pending = Some(composer);
        cx.notify();
    }

    fn dismiss_nudge(&mut self, cx: &mut Context<Self>) {
        self.place.spec.handoff_nudge_dismissed = true;
        let update = TabUpdate {
            nudge_dismissed: Some(true),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
    }

    /// The tab holds the session it started, and opens it once the row is listed.
    /// `onSessionStarted`: a new session may be nudged again.
    fn started(
        &mut self,
        row: &ActiveSession,
        stream: Option<super::model::PreOpenedStream>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attached = None;
        kinds::request(&self.place, Change::DropDocs(HANDOFF), cx);
        if row.session.lead {
            self.seat(&row.session.id, cx);
        }
        self.bind(row, stream, true, window, cx);
    }

    fn bind(
        &mut self,
        row: &ActiveSession,
        stream: Option<super::model::PreOpenedStream>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = &row.session;
        self.place.spec.key = Some(session.id.clone());
        self.place.spec.handoff_nudge_dismissed = false;
        // WHY: the Lead that took the message can be one another desktop started on other picks.
        if session.lead {
            self.place.spec.picks = Picks {
                harness: Some(session.harness),
                chat_permission: session.requested_permission_mode,
                ..Picks::default()
            };
        }
        (self.place.spec.picks.harness).get_or_insert(session.harness);
        let update = TabUpdate {
            key: Some(row.session.id.clone()),
            nudge_dismissed: Some(false),
            picks: Some(self.place.spec.picks.clone()),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
        // `seenWithoutPlan`: it had none before its first turn, though its first read may hold one.
        if let Some(nav) = self.shared.navigation.upgrade() {
            let id = row.session.id.clone();
            nav.update(cx, |n, _| n.plan_seen_without.insert(id));
        }
        self.shared.sessions.update(cx, |q, cx| q.invalidate(cx));
        self.open_with_stream(row.clone(), focus, stream, window, cx);
    }

    /// Opens the model once the row is listed; a model whose open failed is replaced, so the
    /// list's next read retries it. `focus` is false for a tab out of sight, which a late open
    /// must not take focus from.
    fn build(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let failed = self
            .model
            .as_ref()
            .is_some_and(|m| m.read(cx).entry().is_none() && m.read(cx).error().is_some());
        if self.model.is_some() && !failed {
            return;
        }
        let Some(id) = self.place.spec.key.clone() else {
            return self.pend(window, cx);
        };
        let Some(rows) = self.shared.sessions.read(cx).current(cx) else {
            return;
        };
        match rows.iter().find(|a| a.session.id == id).cloned() {
            Some(row) => self.open(row, focus, window, cx),
            None => self.restore(id, window, cx),
        }
    }

    fn shown(&self, cx: &App) -> bool {
        (self.shared.navigation.upgrade())
            .filter(|_| !self.in_panel())
            .is_some_and(|n| n.read(cx).shows(&self.place.workstream, self.place.tab, cx))
    }

    /// `restoreSessionIfNeeded`: a session the server no longer runs opens from its log. Not a
    /// starting row: it can miss the live list, and a model opened unlisted stays so. A restart
    /// or a lost harness leaves a dead row idle.
    fn restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.read_ended(id, window, cx, |this, row, window, cx| {
            let matches = this.place.spec.key.as_deref() == Some(row.session.id.as_str());
            let unopened = (this.model.as_ref())
                .is_none_or(|m| m.read(cx).entry().is_none() && m.read(cx).error().is_some());
            if matches && unopened {
                this.open(row, this.shown(cx), window, cx);
            }
            matches && unopened
        });
    }

    fn read_ended(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, ActiveSession, &mut Window, &mut Context<Self>) -> bool + 'static,
    ) {
        if let Some(restoring) = &mut self.restoring {
            if restoring.id == id {
                restoring.recheck = true;
                return;
            }
            self.restoring = None;
        }
        let Some(client) = self.shared.connection.read(cx).client() else {
            return;
        };
        let ws = self.place.workstream.clone();
        let reply = self
            .shared
            .io
            .spawn(async move { client.list_sessions(ws).await });
        let requested = id.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let ended = (reply
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter())
            .find(|s| s.id == id && (is_terminal(s.state) || s.state == SessionState::Idle));
            let _ = this.update_in(cx, |this, window, cx| {
                let recheck = this.restoring.take().is_some_and(|r| r.recheck);
                let workstream = (this.shared.workstreams.read(cx).current(cx))
                    .and_then(|list| list.iter().find(|w| w.item.id == this.place.workstream))
                    .map(|w| w.item.clone());
                let opened = match ended.zip(workstream) {
                    Some((session, workstream)) => {
                        let row = ActiveSession {
                            session,
                            workstream,
                            background_pending: false,
                            glance: None,
                        };
                        then(this, row, window, cx)
                    }
                    None => false,
                };
                if !opened {
                    this.after_read_ended(&id, recheck, window, cx);
                }
            });
        });
        self.restoring = Some(Restoring {
            id: requested,
            recheck: false,
            _task: task,
        });
    }

    fn after_read_ended(
        &mut self,
        requested: &str,
        recheck: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(seat) = self.seat_to_follow(cx) {
            if self.shared.row(&seat, cx).is_some() || seat != requested || recheck {
                self.follow_seat(window, cx);
            }
            return;
        }
        if let Some(key) = self.place.spec.key.as_deref()
            && (self.shared.row(key, cx).is_some() || key != requested || recheck)
        {
            self.build(self.shown(cx), window, cx);
        }
    }

    /// `unsentFromLastLoad`: the model starts from the sends saved for its session.
    fn open(
        &mut self,
        row: ActiveSession,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_with_stream(row, focus, None, window, cx);
    }

    fn open_with_stream(
        &mut self,
        row: ActiveSession,
        focus: bool,
        stream: Option<super::model::PreOpenedStream>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restoring = None;
        self.origin = Some(row.session.origin);
        self.hold(row.session.clone(), cx);
        // Kept on the tab, so closing it later never has to guess (`markAgentTabSeen`).
        if self.place.spec.origin != self.origin {
            self.place.spec.origin = self.origin;
            let update = TabUpdate {
                origin: self.origin,
                ..Default::default()
            };
            kinds::update(&self.place, update, cx);
        }
        // The review may already hold the session's model; the tab shares it.
        let Some(model) = live::restore_with_stream(&row.session, stream, cx) else {
            return;
        };
        let s = &self.shared;
        let (connection, io) = (s.connection.clone(), s.io.clone());
        let drafts = s.drafts.clone();
        let pending = self.pending.take();
        let view = cx.new(|cx| {
            SessionView::new(
                &row,
                model.clone(),
                connection,
                io,
                drafts,
                pending,
                window,
                cx,
            )
        });
        let composer = view.read(cx).composer.clone();
        self.follow(&composer, window, cx);
        let transcript = view.read(cx).transcript.clone();
        let session = model.read(cx).id().to_string();
        let mut last_rev = model.read(cx).structural_rev();
        self._model = vec![
            cx.observe_in(&model, window, move |this, model, window, cx| {
                this.settle_clear(window, cx);
                let rev = model.read(cx).structural_rev();
                if rev == last_rev {
                    return;
                }
                last_rev = rev;
                if let (true, Some(nav)) = (
                    model.read(cx).sign_in_card_closed(),
                    this.shared.navigation.upgrade(),
                ) {
                    let id = model.read(cx).id().to_string();
                    nav.update(cx, |n, cx| n.forget_reauth(&id, cx));
                }
                this.attach_handoff(cx);
                cx.defer_in(window, Self::settle_ask);
                cx.notify()
            }),
            // The index can prove a shell write after the model last changed.
            cx.observe_global::<super::written::Written>(|this, cx| this.attach_handoff(cx)),
            cx.subscribe(&transcript, move |this, _, event: &TranscriptEvent, cx| {
                let Some(nav) = this.shared.navigation.upgrade() else {
                    return;
                };
                match event {
                    TranscriptEvent::OpenSettings(harness) => {
                        let harness = harness.map(HarnessTab::from);
                        let session = session.clone();
                        cx.defer(move |cx| {
                            nav.update(cx, |n, cx| n.begin_reauth(session, harness, cx))
                        });
                    }
                    TranscriptEvent::OpenSender(id) => {
                        let id = id.clone();
                        cx.defer(move |cx| open_sender(nav, id, cx));
                    }
                    TranscriptEvent::Preview(_) => {}
                }
            }),
            cx.subscribe_in(
                &model,
                window,
                move |this, _, notice, window, cx| match notice {
                    SessionNotice::NeedsYou => this.needs_you(&row, window, cx),
                    SessionNotice::Rewind { text, first } => this.rewound(text, *first, window, cx),
                    SessionNotice::Toast { title, body, tone } => {
                        if let Some(nav) = this.shared.navigation.upgrade() {
                            let toast = Toast::new(*title, *tone).body(body.clone());
                            nav.update(cx, |n, cx| n.show_toast(toast, cx));
                        }
                    }
                    SessionNotice::LeadHandoff(successor) => {
                        this.seat(successor, cx);
                        let past = this.place.tab == PAST_LEAD;
                        let nav = this.shared.navigation.upgrade();
                        if let Some(nav) = nav.filter(|_| past) {
                            let workstream = this.place.workstream.clone();
                            nav.update(cx, |n, cx| n.show_lead(&workstream, None, cx));
                        }
                    }
                    SessionNotice::PermissionModeRolledBack {
                        rejected,
                        confirmed,
                    } => {
                        if this.place.spec.picks.permission == Some(*rejected) {
                            let mut picks = this.place.spec.picks.clone();
                            picks.permission = *confirmed;
                            this.set_picks(picks, cx);
                        }
                    }
                    SessionNotice::Returned
                    | SessionNotice::Failed(_)
                    | SessionNotice::ErrorCleared => {}
                },
            ),
            // The user may have just signed in elsewhere.
            cx.observe_window_activation(window, |this, window, cx| {
                if let Some(model) = this.model.clone().filter(|_| window.is_window_active()) {
                    model.update(cx, |m, cx| m.check_auth(cx));
                }
            }),
        ];
        // Built while the shell renders, so the focus waits for the frame.
        if focus {
            cx.defer_in(window, Self::attend);
        }
        let owners = {
            let view = view.read(cx);
            [view.transcript.entity_id(), view.composer.entity_id()]
        };
        owners
            .into_iter()
            .for_each(|owner| self.watch_images(owner, cx));
        self.model = Some(model);
        self.view = Some(view);
        self.mark_replaced(cx);
        cx.notify();
    }

    fn watch_images(&self, owner: EntityId, cx: &mut App) {
        let (nav, ws, tab) = (
            self.shared.navigation.clone(),
            self.place.workstream.clone(),
            self.place.tab,
        );
        let shown: Shown = Rc::new(move |cx: &App| {
            nav.upgrade()
                .is_some_and(|n| n.read(cx).shows(&ws, tab, cx))
        });
        ImageCache::watch_shown(cx, owner, shown);
    }

    /// `maybeNotifyTransition`: only for a session out of view, as `notifyNeedsAttention` words it.
    fn needs_you(&self, row: &ActiveSession, window: &Window, cx: &mut App) {
        let (ws, tab) = (&self.place.workstream, self.place.tab);
        let Some(nav) = self.shared.navigation.upgrade() else {
            return;
        };
        if window.is_window_active() && nav.read(cx).shows(ws, tab, cx) {
            return;
        }
        let asked = self.model.as_ref().and_then(|m| m.read(cx).entry());
        // WHY: the device driving a turn answers its asks, but nobody drives a goal's.
        let elsewhere = asked.is_some_and(|e| e.turn_author == TurnAuthor::Other);
        if elsewhere && !self.goal_running(cx) {
            return;
        }
        let settings = nav.read(cx).services.settings.read(cx).view();
        let project = nav.read(cx).project_name(&row.workstream.project_path, cx);
        let (by, agent) = match row.session.lead {
            true => (By::Lead { project: &project }, "Lead".to_string()),
            false => (
                By::Workstream(&row.workstream.title),
                crate::format::agent_name(&row.session),
            ),
        };
        let from = notifications::Source {
            id: ws,
            by,
            about: About::Session {
                session_id: row.session.id.clone(),
            },
            ask: Some(Ask {
                request: asked.and_then(|e| {
                    let question = e.view.pending_question.as_ref().map(|q| &q.request_id);
                    let permission = e.view.pending_permission.as_ref().map(|p| &p.request_id);
                    question.or(permission).cloned()
                }),
            }),
        };
        let (need, what) = asked.map_or((Need::Answer, String::new()), |entry| {
            let need = match entry.view.pending_question {
                Some(_) => Need::Question,
                None => Need::Permission,
            };
            let titles = |id: &str| crate::services::agent_title(id, cx);
            (need, pending_line(entry, naming(entry, &titles)))
        });
        notifications::needs_attention(settings.as_ref(), from, &agent, need, &what, cx);
    }

    fn attend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.session_id().is_some_and(|id| ask::wanted(id, cx));
        let shown = wanted && self.show_ask(window, cx);
        if wanted
            && !shown
            && let Some(transcript) = self.transcript(cx)
        {
            transcript.update(cx, |t, cx| t.scroll_to_bottom(cx));
        }
        if wanted && (shown || self.asks_known(cx)) {
            ask::settle(cx);
        }
        if shown {
            return;
        }
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
    }

    fn show_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let shown = (self.view.clone()).and_then(|v| v.update(cx, |v, cx| v.reveal_ask(cx)));
        self.asked = shown;
        if let Some((_, focus)) = &self.asked {
            focus.focus(window, cx);
        }
        self.asked.is_some()
    }

    fn settle_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.model.clone() else {
            return;
        };
        let open = |request: &str, cx: &App| {
            (model.read(cx).entry()).is_some_and(|e| store::asks(&e.view, request))
        };
        if let Some((_, focus)) = self.asked.take_if(|(request, _)| !open(request, cx))
            && focus.contains_focused(window, cx)
        {
            return self.next_ask(window, cx);
        }
        if !ask::wanted(model.read(cx).id(), cx) || !self.shown_or_led(cx) {
            return;
        }
        let shown = self.show_ask(window, cx);
        let known = self.asks_known(cx);
        if !shown
            && known
            && let Some(transcript) = self.transcript(cx)
        {
            transcript.update(cx, |t, cx| t.scroll_to_bottom(cx));
        }
        if shown || known {
            ask::settle(cx);
        }
    }

    fn asks_known(&self, cx: &App) -> bool {
        (self.model.as_ref().and_then(|m| m.read(cx).entry()))
            .is_some_and(|e| e.link == store::Link::Attached || is_terminal(e.view.state))
    }

    fn next_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_ask(window, cx)
            && let Some(composer) = self.composer(cx)
        {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
    }

    fn shown_or_led(&self, cx: &App) -> bool {
        self.in_panel() || self.shown(cx)
    }

    pub fn stop_active(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = &self.model
            && model
                .read(cx)
                .entry()
                .is_some_and(|e| store::is_busy(&e.view))
        {
            model.update(cx, |m, cx| m.stop(cx));
        }
    }

    /// `session.stop`, bound only while a turn runs, as `ProjectPage` registers it.
    fn stop(&mut self, _: &SessionStop, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(model) = &self.model {
            model.update(cx, |m, cx| m.stop(cx));
        }
        // WHY: Stop can hand unread messages back to the composer; a focused text box keeps its focus.
        if let Some(composer) = self.composer(cx).filter(|_| self.focus.is_focused(window)) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
    }

    /// `session.historyPrev`, only from the composer.
    fn history_prev(
        &mut self,
        _: &SessionHistoryPrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| c.history_prev(window, cx));
        }
    }

    fn history_next(
        &mut self,
        _: &SessionHistoryNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| c.history_next(window, cx));
        }
    }

    fn composer_has_draft(&self, window: &Window, cx: &App) -> bool {
        self.composer(cx).is_some_and(|c| {
            let c = c.read(cx);
            c.input_focused(window, cx) && !c.text(cx).is_empty()
        })
    }

    fn scroll_page_up(&mut self, _: &SessionScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_page_up(cx));
        }
    }

    fn scroll_page_down(
        &mut self,
        _: &SessionScrollPageDown,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_page_down(cx));
        }
    }

    fn scroll_top(&mut self, _: &SessionScrollTop, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_to_top(cx));
        }
    }

    fn scroll_bottom(&mut self, _: &SessionScrollBottom, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_to_bottom(cx));
        }
    }

    fn scroll_top_if_empty(
        &mut self,
        _: &SessionScrollTopIfEmpty,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer_has_draft(window, cx) {
            return cx.propagate();
        }
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_to_top(cx));
        }
    }

    fn scroll_bottom_if_empty(
        &mut self,
        _: &SessionScrollBottomIfEmpty,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer_has_draft(window, cx) {
            return cx.propagate();
        }
        if let Some(transcript) = self.transcript(cx) {
            transcript.update(cx, |t, cx| t.scroll_to_bottom(cx));
        }
    }

    fn empty_chat_critter(&self, cx: &App) -> Option<AnyElement> {
        if self.in_panel() {
            return None;
        }
        let nav = self.shared.navigation.upgrade()?;
        let nav = nav.read(cx);
        if nav.critter_set() != critter::Set::SciFi
            || nav.is_lead_workstream(&self.place.workstream, cx)
        {
            return None;
        }
        let ws = self
            .shared
            .workstreams
            .read(cx)
            .last()?
            .iter()
            .find(|w| w.item.id == self.place.workstream)?;
        let t = tokens(cx);
        let slot = nav
            .state
            .critter_slots
            .get(&ws.item.id)
            .copied()
            .map_or_else(|| critter::seed(&ws.item.id), usize::from);
        let role = crate::features::projects::row::role_of(ws.item.stage);
        let hue = t.critters.pick(slot);
        Some(
            tracked(
                "empty-chat-critter",
                div().relative().child(critter::full(role, hue, &t)),
            )
            .into_any_element(),
        )
    }

    pub fn dump(&self, cx: &App) -> Value {
        let mut dump = match (&self.view, &self.model) {
            (Some(view), _) => view.read(cx).dump(cx),
            (None, Some(model)) => model.read(cx).dump(),
            (None, None) => Value::Null,
        };
        if let (Some(model), Value::Object(fields)) = (&self.model, &mut dump)
            && let Value::Object(panel) = tasks::dump(model, cx)
        {
            fields.extend(panel);
        }
        dump
    }
}

impl Render for SessionTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self
            .model
            .as_ref()
            .and_then(|m| m.read(cx).entry())
            .is_some_and(|e| store::is_busy(&e.view));
        let body = match (&self.view, &self.pending) {
            (Some(view), _) => view.clone().into_any_element(),
            (None, Some(composer)) => {
                let empty_critter = self.empty_chat_critter(cx);
                super::view::droppable(
                    div()
                        .relative()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .children(empty_critter),
                        )
                        .child(composer.clone()),
                    composer.clone(),
                    cx,
                )
                .into_any_element()
            }
            (None, None) => self.fallback.clone().into_any_element(),
        };
        let replaced = self.replaced && !self.leads();
        let notice = replaced.then(|| self.replaced_notice(cx));
        let body = match notice {
            Some(notice) => div()
                .size_full()
                .flex()
                .flex_col()
                .child(notice)
                .child(div().flex_1().min_h_0().child(body))
                .into_any_element(),
            None => body,
        };
        div()
            .key_context(When::Session.context())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .when(busy, |el| el.on_action(cx.listener(Self::stop)))
            .when(self.view.is_some(), |el| {
                el.on_action(cx.listener(Self::on_clear))
                    .on_action(cx.listener(Self::scroll_page_up))
                    .on_action(cx.listener(Self::scroll_page_down))
                    .on_action(cx.listener(Self::scroll_top))
                    .on_action(cx.listener(Self::scroll_bottom))
                    .on_action(cx.listener(Self::scroll_top_if_empty))
                    .on_action(cx.listener(Self::scroll_bottom_if_empty))
            })
            .on_action(cx.listener(Self::history_prev))
            .on_action(cx.listener(Self::history_next))
            .on_action(cx.listener(|this, _: &SessionTogglePlan, _, cx| {
                if !this.model.as_ref().is_some_and(|m| m.read(cx).is_lead()) {
                    tasks::toggle(cx);
                }
            }))
            .child(body)
    }
}

/// `openSender`: the live session's tab, else a tab here holding its PTY, else the running
/// terminal agent's, else an ended session's in its workstream; a warn toast when none is found.
/// Its lists are read before it navigates, so the tab opens ahead of the page's default one.
fn open_sender(nav: Entity<Navigation>, id: String, cx: &mut App) {
    let live = nav.read(cx).sessions.read(cx).last().and_then(|rows| {
        rows.iter()
            .find(|a| a.session.id == id)
            .map(|a| (a.workstream.clone(), a.session.clone()))
    });
    if let Some((ws, session)) = live {
        return nav.update(cx, |n, cx| {
            n.open_session(&session, &ws.project_path, cx);
        });
    }
    let holds = |k: &str| k.rsplit_once('@').is_some_and(|(_, t)| t == id);
    let held = nav.read(cx).state.tabs.iter().find_map(|(ws, tabs)| {
        (tabs.tabs.iter())
            .find(|t| t.spec.key.as_deref().is_some_and(holds))
            .map(|t| (ws.clone(), t.spec.clone()))
    });
    if let Some((ws, spec)) = held {
        return nav.update(cx, |n, cx| {
            n.reveal_tab(&ws, spec, cx);
        });
    }
    let services = nav.read(cx).services.clone();
    let Some(client) = services.connection.read(cx).client() else {
        return;
    };
    let workstreams: Vec<String> = (services.workstreams.read(cx).current(cx))
        .map(|list| list.iter().map(|w| w.item.id.clone()).collect())
        .unwrap_or_default();
    let sender = services.io.spawn(async move {
        let agent = (client.list_pty_agents(None).await.ok())
            .and_then(|list| list.into_iter().find(|a| a.terminal_id == id));
        if let Some(agent) = agent {
            return Some(Sender::Pty(agent));
        }
        let mut tasks = tokio::task::JoinSet::new();
        for ws in workstreams {
            let (client, id) = (client.clone(), id.clone());
            tasks.spawn(async move {
                client
                    .list_sessions(ws)
                    .await
                    .ok()
                    .into_iter()
                    .flatten()
                    .find(|s| s.id == id)
            });
        }
        while let Some(res) = tasks.join_next().await {
            if let Ok(Some(session)) = res {
                return Some(Sender::Ended(session));
            }
        }
        None
    });
    cx.spawn(async move |cx| {
        let sender = sender.await.ok().flatten();
        nav.update(cx, |n, cx| match sender {
            Some(Sender::Pty(agent)) => {
                let spec = TabSpec {
                    kind: TERMINAL.into(),
                    key: Some(format!("attach@{}", agent.terminal_id)),
                    title: agent.engine_id.clone(),
                    adopted: true,
                    ..Default::default()
                };
                n.reveal_tab(&agent.workstream_id, spec, cx);
            }
            Some(Sender::Ended(session)) => {
                if let Some(ws) = n.workstream(&session.workstream_id, cx) {
                    n.open_session(&session, &ws.item.project_path, cx);
                }
            }
            None => n.show_toast(
                Toast::new("Agent not found", Tone::Warn)
                    .body("It has ended, or its workstream is archived."),
                cx,
            ),
        });
    })
    .detach();
}

enum Sender {
    Pty(PtyAgent),
    Ended(Session),
}
