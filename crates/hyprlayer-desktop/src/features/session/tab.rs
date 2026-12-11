//! Sessions as `session` tabs (`tabs::kinds`): each tab builds its model and view once the
//! session's row is listed. A closed tab ends its session unless an agent spawned it.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Task, WeakEntity, Window,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{LeadView, PtyAgent, Session, SessionOrigin, SessionState, Stage};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::rpc::WorkstreamView;
use serde_json::{json, Value};

use gpui_component::button::Button;
use gpui_component::{Sizable as _, WindowExt as _};
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_ui::button::Variant;
use hyprlayer_ui::dialog::{confirm_footer as footer, sized, Size as DialogSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::composer::{Composer, ComposerEvent};
use super::drafts::{self, Drafts};
use super::live;
use super::model::{SessionModel, SessionNotice, Watch};
use super::store;
use super::tasks;
use super::tools::detect_handoff_doc;
use super::transcript::{Transcript, TranscriptEvent};
use super::view::SessionView;
use crate::connection::Connection;
use crate::features::goals::GoalRequest;
use crate::features::terminal::TERMINAL;
use crate::io::Io;
use crate::keymap::{
    SessionClear, SessionHistoryNext, SessionHistoryPrev, SessionScrollBottom,
    SessionScrollBottomIfEmpty, SessionScrollPageDown, SessionScrollPageUp, SessionScrollTop,
    SessionScrollTopIfEmpty, SessionStop, SessionTogglePlan, When,
};
use crate::navigation::toast::{Toast, Tone};
use crate::navigation::HarnessTab;
use crate::navigation::{Navigation, Route};
use crate::notifications;
use crate::query::Query;
use crate::tabs::kinds::{self, Change, TabKind, TabPlace, TabUpdate};
use crate::tabs::tree::Picks;
use crate::tabs::tree::TabSpec;
use crate::tabs::tree::{AttachedDoc, HANDOFF};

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
    #[allow(clippy::too_many_arguments)]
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
            let key = drafts::key(&target, &format!("tab:{}:{}", place.workstream, place.tab));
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
        let Some(composer) = SessionTab::of(view).and_then(|tab| tab.read(cx).composer(cx)) else {
            return false;
        };
        window.defer(cx, move |window, cx| {
            composer.update(cx, |c, cx| c.focus(window, cx))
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

pub struct SessionTab {
    shared: Rc<Shared>,
    place: TabPlace,
    fallback: AnyView,
    /// A click inside the tab lands here, so it stays in the `Session` key context.
    focus: FocusHandle,
    /// Known once the session's row is listed.
    origin: Option<SessionOrigin>,
    model: Option<Entity<SessionModel>>,
    pub view: Option<Entity<SessionView>>,
    /// A tab with no session yet: its composer, whose first send starts one and which the
    /// session's view then keeps.
    pending: Option<Entity<Composer>>,
    /// The log read for a session the live list no longer holds.
    restoring: Option<Task<()>>,
    /// The handoff this tab last asked to attach, so a re-render doesn't ask again.
    attached: Option<String>,
    /// The Lead that replaced this tab's, as last shown.
    successor: Option<String>,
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
            this.build(this.shown(cx), window, cx)
        });
        let workstreams = cx.observe_in(&shared.workstreams, window, |this, _, window, cx| {
            this.build(this.shown(cx), window, cx)
        });
        let leads = cx.observe(&shared.leads, |this, _, cx| {
            let successor = this.successor(cx);
            if this.successor != successor {
                this.successor = successor;
                cx.notify();
            }
        });
        let mut this = Self {
            shared,
            place,
            fallback,
            focus: cx.focus_handle(),
            origin: None,
            model: None,
            view: None,
            pending: None,
            restoring: None,
            attached: None,
            successor: None,
            _composer: Vec::new(),
            _sessions: sessions,
            _workstreams: workstreams,
            _leads: leads,
            _model: Vec::new(),
        };
        this.successor = this.successor(cx);
        this.build(true, window, cx);
        this
    }

    pub fn of(view: &AnyView) -> Option<Entity<Self>> {
        view.clone().downcast::<Self>().ok()
    }

    pub fn model(&self) -> Option<&Entity<SessionModel>> {
        self.model.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn open_for_test(
        &mut self,
        row: ActiveSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(row, false, window, cx);
    }

    pub fn session_id(&self) -> Option<&str> {
        self.place.spec.key.as_deref()
    }

    fn successor(&self, cx: &App) -> Option<String> {
        let id = self.session_id()?;
        let leads = self.shared.leads.read(cx).last()?;
        let lead = leads.iter().find(|l| l.replaced.iter().any(|r| r == id))?;
        lead.session_id.clone()
    }

    fn replaced_notice(&self, successor: String, cx: &App) -> AnyElement {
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
                    nav.update(cx, |nav, cx| {
                        nav.select_agent_tab(&workstream, &successor, "Lead Engineer", cx)
                    });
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
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child("A newer Lead replaced this one. Messages you send here go to it.")
            .child(tracked("lead-replaced:open", open))
            .into_any_element()
    }

    pub fn workstream(&self) -> &str {
        &self.place.workstream
    }

    /// The status bar's picks for this tab.
    pub fn picks(&self) -> &Picks {
        &self.place.spec.picks
    }

    /// Kept on the tab's spec, so a relaunch starts on them.
    pub fn set_picks(&mut self, picks: Picks, cx: &mut App) {
        self.place.spec.picks = picks.clone();
        let update = TabUpdate {
            picks: Some(picks),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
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
        let (tab, dismissed) = (self.place.tab, self.place.spec.handoff_nudge_dismissed);
        composer.update(cx, |c, cx| {
            c.set_docs(Rc::new(move |stage: Stage, cx: &App| {
                (nav.upgrade())
                    .map(|n| n.read(cx).tab_docs(&ws, tab, stage))
                    .unwrap_or_default()
            }));
            c.set_nudge_dismissed(dismissed, cx);
        });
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
                    let spec = GoalRequest::Start(start.clone()).tab();
                    kinds::request(&this.place, Change::Open(spec), cx);
                }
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
                ComposerEvent::Sent | ComposerEvent::JumpTo(_) | ComposerEvent::ShowAsk(_) => {}
            },
        )];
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
            && (self.shared.navigation.upgrade()).is_some_and(|nav| nav.read(cx).shows(ws, tab));
        let looping = (self.view.as_ref())
            .is_some_and(|view| view.read(cx).transcript.read(cx).goal_running(cx));
        if !shown && !looping {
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
        let live = (self.model.as_ref())
            .and_then(|m| m.read(cx).entry())
            .is_some_and(|e| e.live && !is_terminal(e.view.state));
        if !live {
            return self.reset(window, cx);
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
                    tab.update(cx, |t, cx| t.reset(window, cx));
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
        self.reset(window, cx);
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| {
                if c.text(cx).trim().is_empty() {
                    c.set_draft("/resume_handoff", window, cx);
                }
            });
        }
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
            self.clear(window, cx);
        }
    }

    fn on_clear(&mut self, _: &SessionClear, window: &mut Window, cx: &mut Context<Self>) {
        self.clear(window, cx);
    }

    /// `resetSession`: ends the session and unbinds the tab; its composer stays, unstarted.
    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.place.spec.key.take() {
            self.shared.end(id, false, cx);
        }
        self.place.spec.adopted = false;
        kinds::request(&self.place, Change::Unbind, cx);
        let draft = format!("tab:{}:{}", self.place.workstream, self.place.tab);
        let composer = self.view.take().map(|v| v.read(cx).composer.clone());
        self.model = None;
        self._model.clear();
        self.shared.watch.update(cx, |w, _| w.schedule());
        if let Some(composer) = composer {
            composer.update(cx, |c, cx| c.detach(&draft, cx));
            self.follow(&composer, window, cx);
            composer.update(cx, |c, cx| c.focus(window, cx));
            self.pending = Some(composer);
        }
        cx.notify();
    }

    /// `onRewind`'s draft, set after a reset so it is saved under the unstarted tab's key.
    fn rewound(&mut self, text: &str, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        if first {
            self.reset(window, cx);
        }
        if let Some(composer) = self.composer(cx) {
            composer.update(cx, |c, cx| c.set_draft(text, window, cx));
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
        let draft = format!("tab:{}:{}", self.place.workstream, self.place.tab);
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
        self.place.spec.key = Some(row.session.id.clone());
        self.place.spec.handoff_nudge_dismissed = false;
        let update = TabUpdate {
            key: Some(row.session.id.clone()),
            nudge_dismissed: Some(false),
            ..Default::default()
        };
        kinds::update(&self.place, update, cx);
        self.attached = None;
        kinds::request(&self.place, Change::DropDocs(HANDOFF), cx);
        // `seenWithoutPlan`: it had none before its first turn, though its first read may hold one.
        if let Some(nav) = self.shared.navigation.upgrade() {
            let id = row.session.id.clone();
            nav.update(cx, |n, _| n.plan_seen_without.insert(id));
        }
        self.shared.sessions.update(cx, |q, cx| q.invalidate(cx));
        self.open_with_stream(row.clone(), true, stream, window, cx);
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
            .is_some_and(|n| n.read(cx).shows(&self.place.workstream, self.place.tab))
    }

    /// `restoreSessionIfNeeded`: a session the server no longer runs opens from its log. Not a
    /// starting row: it can miss the live list, and a model opened unlisted stays so. A restart
    /// or a lost harness leaves a dead row idle.
    fn restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = (self.restoring.is_none())
            .then(|| self.shared.connection.read(cx).client())
            .flatten()
        else {
            return;
        };
        let ws = self.place.workstream.clone();
        let reply = self
            .shared
            .io
            .spawn(async move { client.list_sessions(ws).await });
        self.restoring = Some(cx.spawn_in(window, async move |this, cx| {
            let ended = (reply
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter())
            .find(|s| s.id == id && (is_terminal(s.state) || s.state == SessionState::Idle));
            let _ = this.update_in(cx, |this, window, cx| {
                this.restoring = None;
                let workstream = (this.shared.workstreams.read(cx).current(cx))
                    .and_then(|list| list.iter().find(|w| w.item.id == this.place.workstream))
                    .map(|w| w.item.clone());
                let unopened = (this.model.as_ref())
                    .is_none_or(|m| m.read(cx).entry().is_none() && m.read(cx).error().is_some());
                if let (true, Some(session), Some(workstream)) = (unopened, ended, workstream) {
                    let focus = this.shown(cx);
                    this.open(
                        ActiveSession {
                            session,
                            workstream,
                            background_pending: false,
                            glance: None,
                        },
                        focus,
                        window,
                        cx,
                    );
                }
            });
        }));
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
        self.origin = Some(row.session.origin);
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
            cx.observe(&model, move |this, model, cx| {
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
                        if let Some(nav) = this.shared.navigation.upgrade() {
                            let workstream = &this.place.workstream;
                            let tab = this.place.tab;
                            nav.update(cx, |nav, cx| {
                                let focused = nav.current_tabs().is_some_and(|(id, tabs)| {
                                    id == workstream && tabs.active.get(&tabs.focused) == Some(&tab)
                                });
                                if focused {
                                    nav.select_agent_tab(
                                        workstream,
                                        successor,
                                        "Lead Engineer",
                                        cx,
                                    );
                                }
                            });
                        }
                    }
                    SessionNotice::Returned => {}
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
            window.defer(cx, move |window, cx| {
                composer.update(cx, |c, cx| c.focus(window, cx))
            });
        }
        self.model = Some(model);
        self.view = Some(view);
        cx.notify();
    }

    /// `maybeNotifyTransition`: only for a session out of view, as `notifyNeedsAttention` words it.
    fn needs_you(&self, row: &ActiveSession, window: &Window, cx: &mut App) {
        let (ws, tab) = (&self.place.workstream, self.place.tab);
        let Some(nav) = self.shared.navigation.upgrade() else {
            return;
        };
        if window.is_window_active() && nav.read(cx).shows(ws, tab) {
            return;
        }
        let settings = nav.read(cx).services.settings.read(cx).view();
        let from = notifications::Source {
            id: ws,
            title: &row.workstream.title,
        };
        notifications::needs_attention(settings.as_ref(), from, row.session.stage.as_str(), cx);
    }

    pub fn stop_active(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = &self.model {
            if model
                .read(cx)
                .entry()
                .is_some_and(|e| store::is_busy(&e.view))
            {
                model.update(cx, |m, cx| m.stop(cx));
            }
        }
    }

    /// `session.stop`, bound only while a turn runs, as `ProjectPage` registers it.
    fn stop(&mut self, _: &SessionStop, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(model) = &self.model {
            model.update(cx, |m, cx| m.stop(cx));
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

    pub fn dump(&self, cx: &App) -> Value {
        let mut dump = match (&self.view, &self.model) {
            (Some(view), _) => view.read(cx).dump(cx),
            (None, Some(model)) => model.read(cx).dump(),
            (None, None) => Value::Null,
        };
        if let (Some(model), Value::Object(fields)) = (&self.model, &mut dump) {
            if let Value::Object(panel) = tasks::dump(model, cx) {
                fields.extend(panel);
            }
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
            (None, Some(composer)) => super::view::droppable(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0())
                    .child(composer.clone()),
                composer.clone(),
                cx,
            )
            .into_any_element(),
            (None, None) => self.fallback.clone().into_any_element(),
        };
        let notice = (self.successor.clone()).map(|s| self.replaced_notice(s, cx));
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
            .on_action(|_: &SessionTogglePlan, _, cx| tasks::toggle(cx))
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
            n.go(Route::workstream(&ws.project_path, &ws.id), cx);
            n.open_session_tab(&session, cx);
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
                    n.go(Route::workstream(&ws.item.project_path, &ws.item.id), cx);
                    n.open_session_tab(&session, cx);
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

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::{Harness, SessionEvent, Stage};
    use hyprlayer_models::{
        Session, SessionOrigin, SessionState, Workstream, WorkstreamStatus, WorktreeMode,
    };
    use hyprlayer_server::streams::SessionFrame;
    use hyprlayer_ui::theme;

    use super::*;
    use crate::appearance::{look, ThemeMode};
    use crate::config::Config;
    use crate::features::session::kept::Kept;
    use crate::features::session::rows::TAIL_ITEMS;
    use crate::features::session::store::tests::restored;
    use crate::query::fetch;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ScrollState {
        offset: f32,
        max: f32,
        viewport: f32,
        following: bool,
        start: usize,
        end: usize,
        top_level: usize,
    }

    struct HarnessCtx<'a> {
        tab: Entity<SessionTab>,
        model: Entity<SessionModel>,
        transcript: Entity<Transcript>,
        composer: Entity<Composer>,
        vcx: &'a mut VisualTestContext,
        _dir: TempDir,
    }

    impl HarnessCtx<'_> {
        fn state(&self) -> ScrollState {
            let (offset, max, viewport, following, start, end, top_level) = self
                .transcript
                .read_with(&*self.vcx, |t, _| t.scroll_state_for_test());
            ScrollState {
                offset,
                max,
                viewport,
                following,
                start,
                end,
                top_level,
            }
        }

        fn draw(&mut self) {
            self.vcx.run_until_parked();
            self.vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            self.vcx.run_until_parked();
            self.vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            self.vcx.run_until_parked();
        }

        fn press(&mut self, keystrokes: &str) {
            self.vcx.simulate_keystrokes(keystrokes);
            self.draw();
        }

        fn focus_composer(&mut self) {
            let composer = self.composer.clone();
            self.vcx.update(|window, cx| {
                composer.update(cx, |c, cx| c.focus(window, cx));
            });
            self.draw();
        }

        fn draft(&self) -> String {
            self.composer.read_with(&*self.vcx, |c, cx| c.text(cx))
        }

        fn cursor(&self) -> usize {
            self.composer
                .read_with(&*self.vcx, |c, cx| c.cursor_offset(cx))
        }

        fn rebuilds(&self) -> u64 {
            self.transcript
                .read_with(&*self.vcx, |t, _| t.rebuilds_for_test())
        }

        fn structural_rev(&self) -> u64 {
            self.model.read_with(&*self.vcx, |m, _| m.structural_rev())
        }
    }

    fn make_turns(turns: usize) -> Vec<SessionEvent> {
        (0..turns)
            .flat_map(|i| {
                [
                    SessionEvent::UserMessage {
                        text: format!("User prompt {i}: line one\nline two\nline three"),
                        stage: None,
                        prompt_name: None,
                        client_message_id: None,
                        author: None,
                    },
                    SessionEvent::AssistantText {
                        text: format!(
                            "Assistant reply {i}: paragraph with enough content to fill multiple \
                             vertical lines in the transcript viewport.\n\nSecond paragraph for \
                             turn {i}."
                        ),
                        parent_id: None,
                        injected: false,
                        auth_required: false,
                    },
                ]
            })
            .collect()
    }

    fn setup<'a>(
        events: Vec<SessionEvent>,
        live: bool,
        cx: &'a mut TestAppContext,
    ) -> HarnessCtx<'a> {
        let root = std::env::temp_dir().join(format!("hl-chat-keys-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.chat.keys".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let look = look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::keymap::bind(cx);
            theme::install(look.mode, look.tokens, cx);
        });

        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));
        let drafts = cx.new(|_| Drafts::load(&paths.config, io.clone()));
        let sessions = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c, ()| async move { c.list_active_sessions().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let workstreams = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c, ()| async move { c.list_workstreams(String::new(), false).await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let leads = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c, ()| async move { c.list_leads().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });

        let entry = restored(events, live);
        let session_id = entry.id.clone();
        let model = cx.new(|cx| {
            SessionModel::for_test(
                entry,
                connection.clone(),
                io.clone(),
                watch.clone(),
                kept,
                cx,
            )
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let row = ActiveSession {
            session: Session {
                id: session_id.clone(),
                workstream_id: ws.id.clone(),
                stage: Stage::General,
                harness: Harness::Claude,
                provider_session_id: None,
                cwd: "/repo".into(),
                state: if live {
                    SessionState::Running
                } else {
                    SessionState::Idle
                },
                model: None,
                cost_usd: None,
                started_at: 0.,
                ended_at: None,
                exit_summary: None,
                title: None,
                preview: None,
                archived_at: None,
                working: live,
                last_active_at: None,
                goal: None,
                origin: SessionOrigin::User,
                parent_session_id: None,
                effort: None,
                requested_permission_mode: None,
                permission_mode: None,
                lead: false,
            },
            workstream: ws,
            background_pending: false,
            glance: None,
        };

        let shared = Rc::new(Shared {
            connection: connection.clone(),
            io: io.clone(),
            sessions,
            workstreams,
            watch,
            drafts: drafts.clone(),
            navigation: WeakEntity::new_invalid(),
            leads,
        });
        let place = TabPlace {
            workstream: "ws-1".into(),
            project: "/repo".into(),
            tab: 1,
            spec: TabSpec {
                key: Some(session_id),
                ..Default::default()
            },
        };

        let model_for_tab = model.clone();
        let (tab, vcx) = cx.add_window_view(|window, cx| {
            let fallback = kinds::placeholder("test", cx);
            let view = cx.new(|cx| {
                SessionView::new(
                    &row,
                    model_for_tab.clone(),
                    connection,
                    io,
                    drafts,
                    None,
                    window,
                    cx,
                )
            });
            SessionTab {
                shared,
                place,
                fallback,
                focus: cx.focus_handle(),
                origin: Some(SessionOrigin::User),
                model: Some(model_for_tab),
                view: Some(view),
                pending: None,
                restoring: None,
                attached: None,
                successor: None,
                _composer: Vec::new(),
                _sessions: cx.observe(&cx.entity(), |_, _, _| {}),
                _workstreams: cx.observe(&cx.entity(), |_, _, _| {}),
                _leads: cx.observe(&cx.entity(), |_, _, _| {}),
                _model: Vec::new(),
            }
        });

        let (transcript, composer) = tab.read_with(vcx, |t, cx| {
            let view = t.view.as_ref().expect("session view").read(cx);
            (view.transcript.clone(), view.composer.clone())
        });
        let mut harness = HarnessCtx {
            tab,
            model,
            transcript,
            composer,
            vcx,
            _dir,
        };
        harness.focus_composer();
        harness
    }

    #[gpui::test]
    fn page_up_and_page_down_scroll_viewport_and_manage_follow_with_composer_focused(
        cx: &mut TestAppContext,
    ) {
        let mut h = setup(make_turns(30), false, cx);
        let initial = h.state();
        assert!(initial.following, "starts pinned to bottom");
        assert!(initial.viewport > 100., "has a laid-out viewport");
        assert!(
            initial.max > initial.viewport * 2.,
            "transcript overflows by multiple viewports"
        );
        assert!(
            (initial.offset + initial.max).abs() < 2.,
            "starts scrolled to bottom: offset={} max={}",
            initial.offset,
            initial.max
        );
        assert!(
            h.vcx
                .update(|w, cx| h.composer.read(cx).input_focused(w, cx)),
            "composer has focus"
        );

        // Page Up moves up by ~88% of viewport height and unpins follow mode.
        h.press("pageup");
        let after_up1 = h.state();
        let expected_step = initial.viewport * 0.88;
        let delta1 = after_up1.offset - initial.offset;
        assert!(
            (delta1 - expected_step).abs() < 2.,
            "PageUp should move by ~88% of viewport ({expected_step}), moved {delta1}"
        );
        assert!(!after_up1.following, "scrolling up unpins follow mode");

        // Second Page Up moves another ~88% of viewport height.
        h.press("pageup");
        let after_up2 = h.state();
        let delta2 = after_up2.offset - after_up1.offset;
        assert!(
            (delta2 - expected_step).abs() < 2.,
            "second PageUp should move by ~88% of viewport ({expected_step}), moved {delta2}"
        );
        assert!(!after_up2.following);

        // Page Down moves back down by ~88% of viewport height, staying unpinned.
        h.press("pagedown");
        let after_dn1 = h.state();
        let delta_dn = after_up2.offset - after_dn1.offset;
        assert!(
            (delta_dn - expected_step).abs() < 2.,
            "PageDown should move down by ~88% of viewport ({expected_step}), moved {delta_dn}"
        );
        assert!(!after_dn1.following);

        // Reaching the bottom by Page Down re-pins follow mode.
        h.press("pagedown");
        let after_dn2 = h.state();
        assert!(
            (after_dn2.offset + after_dn2.max).abs() < 2.,
            "second PageDown reaches bottom"
        );
        assert!(
            after_dn2.following,
            "reaching bottom by PageDown re-pins follow mode"
        );

        // Page Up still scrolls the transcript even when the composer has draft text.
        let composer = h.composer.clone();
        h.vcx.update(|window, cx| {
            composer.update(cx, |c, cx| c.set_draft("some draft text", window, cx));
        });
        h.focus_composer();
        h.press("pageup");
        let with_draft = h.state();
        assert!(!with_draft.following);
        assert!(
            (with_draft.offset - after_dn2.offset - expected_step).abs() < 2.,
            "PageUp scrolls transcript with non-empty composer draft"
        );
        assert_eq!(h.draft(), "some draft text");
    }

    #[gpui::test]
    fn ctrl_home_pages_earlier_history_and_ctrl_end_returns_to_bottom_following(
        cx: &mut TestAppContext,
    ) {
        // 80 turns = 160 top-level items (> TAIL_ITEMS = 120).
        let mut h = setup(make_turns(80), false, cx);
        let initial = h.state();
        assert_eq!(initial.top_level, 160);
        assert_eq!(initial.start, 160 - TAIL_ITEMS);
        assert_eq!(initial.end, 160);
        assert!(initial.following);

        // Keep a non-empty draft: Ctrl+Home / Ctrl+End must always scroll the transcript.
        let composer = h.composer.clone();
        h.vcx.update(|window, cx| {
            composer.update(cx, |c, cx| c.set_draft("keep typing", window, cx));
        });
        h.focus_composer();

        h.press("ctrl-home");
        let at_top = h.state();
        assert_eq!(at_top.start, 0, "Ctrl+Home mounts the very first item");
        assert_eq!(
            at_top.end, TAIL_ITEMS,
            "sliding window stays bounded to TAIL_ITEMS"
        );
        assert_eq!(at_top.offset, 0., "Ctrl+Home scrolls to offset 0");
        assert!(!at_top.following, "Ctrl+Home unpins follow mode");
        assert_eq!(h.draft(), "keep typing");

        h.press("ctrl-end");
        let at_bottom = h.state();
        assert_eq!(at_bottom.end, 160, "Ctrl+End mounts the newest items");
        assert!(at_bottom.following, "Ctrl+End pins follow mode");
        assert!(
            (at_bottom.offset + at_bottom.max).abs() < 2.,
            "Ctrl+End reaches the bottom: offset={} max={}",
            at_bottom.offset,
            at_bottom.max
        );
        assert_eq!(h.draft(), "keep typing");
    }

    #[gpui::test]
    fn home_and_end_scroll_when_draft_empty_and_move_cursor_when_non_empty(
        cx: &mut TestAppContext,
    ) {
        let mut h = setup(make_turns(80), false, cx);
        assert!(h.draft().is_empty());

        // Empty draft: Home jumps to top (loading earlier history), End jumps to bottom.
        h.press("home");
        let at_top = h.state();
        assert_eq!(at_top.start, 0);
        assert_eq!(at_top.offset, 0.);
        assert!(!at_top.following);

        h.press("end");
        let at_bottom = h.state();
        assert_eq!(at_bottom.end, 160);
        assert!(at_bottom.following);
        assert!((at_bottom.offset + at_bottom.max).abs() < 2.);

        // Non-empty draft: scroll transcript to a middle position, then Home/End move the caret.
        let composer = h.composer.clone();
        h.vcx.update(|window, cx| {
            composer.update(cx, |c, cx| c.set_draft("hello world", window, cx));
        });
        h.focus_composer();
        h.press("pageup");
        let mid = h.state();
        assert!(!mid.following);
        assert_eq!(h.cursor(), 11);

        h.press("home");
        assert_eq!(
            h.cursor(),
            0,
            "Home with non-empty draft moves cursor to start of line"
        );
        let after_home = h.state();
        assert_eq!(after_home.offset, mid.offset);
        assert_eq!(after_home.start, mid.start);
        assert!(!after_home.following);

        h.press("end");
        assert_eq!(
            h.cursor(),
            11,
            "End with non-empty draft moves cursor to end of line"
        );
        let after_end = h.state();
        assert_eq!(after_end.offset, mid.offset);
        assert_eq!(after_end.start, mid.start);
        assert!(!after_end.following);
    }

    #[gpui::test]
    fn page_down_pages_through_held_window_and_repins_at_tail(cx: &mut TestAppContext) {
        let mut h = setup(make_turns(80), false, cx);
        h.press("ctrl-home");
        assert_eq!(h.state().start, 0);
        assert_eq!(h.state().end, TAIL_ITEMS);
        assert!(!h.state().following);

        // Page down until we cross the held window boundary and reach the true tail.
        let mut paged = false;
        for _ in 0..80 {
            h.press("pagedown");
            let s = h.state();
            if s.end == 160 {
                paged = true;
            }
            if s.following {
                break;
            }
        }
        let final_state = h.state();
        assert!(paged, "PageDown paged in the held tail items");
        assert_eq!(final_state.end, 160);
        assert!(
            final_state.following,
            "continuing PageDown to the end re-pins follow mode"
        );
    }

    #[gpui::test]
    fn ctrl_home_keeps_streaming_fast_path_intact(cx: &mut TestAppContext) {
        let mut h = setup(make_turns(80), true, cx);
        let model = h.model.clone();
        h.vcx.update(|_, cx| {
            model.update(cx, |m, cx| {
                m.drain_frames_for_test(
                    vec![SessionFrame::Bare(SessionEvent::PartialText {
                        text: "Streaming".into(),
                        parent_id: None,
                    })],
                    cx,
                );
            });
        });
        h.draw();

        // Jump to top while streaming; subsequent PartialText deltas stay on the fast path.
        h.press("ctrl-home");
        let (rebuilds_before, struct_before) = (h.rebuilds(), h.structural_rev());
        h.vcx.update(|_, cx| {
            model.update(cx, |m, cx| {
                m.drain_frames_for_test(
                    vec![SessionFrame::Bare(SessionEvent::PartialText {
                        text: " more".into(),
                        parent_id: None,
                    })],
                    cx,
                );
            });
        });
        h.draw();

        assert_eq!(h.structural_rev(), struct_before);
        assert_eq!(
            h.rebuilds(),
            rebuilds_before,
            "PartialText while scrolled to top must not trigger a full rebuild"
        );
        assert_eq!(h.state().start, 0);
        assert!(!h.state().following);
    }

    #[gpui::test]
    fn tab_focus_home_and_end_scroll_even_with_draft(cx: &mut TestAppContext) {
        let mut h = setup(make_turns(80), false, cx);
        let composer = h.composer.clone();
        let tab = h.tab.clone();
        h.vcx.update(|window, cx| {
            composer.update(cx, |c, cx| c.set_draft("saved draft", window, cx));
            let focus = tab.read(cx).focus.clone();
            focus.focus(window, cx);
        });
        h.draw();

        h.press("home");
        assert_eq!(h.state().start, 0);
        assert_eq!(h.state().offset, 0.);
        assert!(!h.state().following);

        h.press("end");
        assert_eq!(h.state().end, 160);
        assert!(h.state().following);
    }

    #[gpui::test]
    fn question_input_keeps_page_up_home_and_end(cx: &mut TestAppContext) {
        let mut events = make_turns(30);
        events.push(SessionEvent::QuestionAsk {
            request_id: "q-1".into(),
            questions: vec![hyprlayer_core::models::Question {
                question: "Pick a branch".into(),
                header: "Branch".into(),
                multi_select: false,
                options: Vec::new(),
            }],
            subject: None,
        });
        let mut h = setup(events, true, cx);
        let composer = h.composer.clone();
        let question = composer.read_with(h.vcx, |c, _| {
            c.question_for_test().expect("question card mounted")
        });
        let input = h.vcx.update(|window, cx| {
            question.update(cx, |q, cx| q.open_other_for_test("hello", window, cx))
        });
        h.draw();

        let initial = h.state();
        assert!(initial.following);

        // Question's Input sits outside `.key_context("Composer")`, so PageUp/Home/End must not
        // scroll the transcript and Home/End must keep moving the caret inside the question input.
        h.press("pageup");
        let after_pgup = h.state();
        assert!((after_pgup.offset - initial.offset).abs() < 2.);
        assert!(after_pgup.following);

        h.press("home");
        h.vcx.simulate_input("X");
        h.draw();
        let after_home = h.state();
        assert!((after_home.offset - initial.offset).abs() < 2.);
        assert!(after_home.following);
        assert_eq!(
            input.read_with(h.vcx, |s, _| s.value().to_string()),
            "Xhello"
        );

        h.press("end");
        h.vcx.simulate_input("Y");
        h.draw();
        let after_end = h.state();
        assert!((after_end.offset - initial.offset).abs() < 2.);
        assert!(after_end.following);
        assert_eq!(
            input.read_with(h.vcx, |s, _| s.value().to_string()),
            "XhelloY"
        );
    }

    /// #261: the Lead dock shows the Lead's ask in a card of its own, and a card is built again
    /// when its view comes back; either way the answers so far must still be there.
    #[gpui::test]
    fn question_answers_survive_another_card_for_the_same_ask(cx: &mut TestAppContext) {
        use gpui::AppContext as _;
        let ask = |question: &str| hyprlayer_core::models::Question {
            question: question.into(),
            header: String::new(),
            multi_select: false,
            options: ["Yes", "No"]
                .map(|label| hyprlayer_core::models::QuestionOption {
                    label: label.into(),
                    description: String::new(),
                })
                .to_vec(),
        };
        let mut events = make_turns(4);
        events.push(SessionEvent::QuestionAsk {
            request_id: "q-1".into(),
            questions: vec![ask("Ship it?"), ask("Tag it?"), ask("Announce it?")],
            subject: None,
        });
        let h = setup(events, true, cx);
        let (composer, model) = (h.composer.clone(), h.model.clone());
        let tab_card = composer.read_with(h.vcx, |c, _| {
            c.question_for_test().expect("question card mounted")
        });
        tab_card.update(h.vcx, |q, cx| q.pick_for_test("No", cx));

        let pending = model.read_with(h.vcx, |m, _| {
            m.entry()
                .and_then(|e| e.view.pending_question.clone())
                .expect("the ask is open")
        });
        let dock_card = h
            .vcx
            .update(|_, cx| cx.new(|cx| super::super::question::Question::new(model, pending, cx)));
        let dump = dock_card.read_with(h.vcx, |q, cx| q.dump(cx));
        assert_eq!(dump["step"], 1, "{dump}");
        assert_eq!(dump["answers"]["Ship it?"], "No", "{dump}");

        dock_card.update(h.vcx, |q, cx| q.pick_for_test("Yes", cx));
        let dump = tab_card.read_with(h.vcx, |q, cx| q.dump(cx));
        assert_eq!(dump["step"], 2, "{dump}");
        assert_eq!(dump["answers"]["Tag it?"], "Yes", "{dump}");
    }
}
