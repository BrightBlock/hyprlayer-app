//! Sessions as `session` tabs (`tabs::kinds`): each tab builds its model and view once the
//! session's row is listed. A closed tab ends its session unless an agent spawned it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyView, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::SessionOrigin;
use hyprlayer_server::client::RpcClient;
use serde_json::Value;

use super::drafts::{self, Drafts};
use super::model::{SessionModel, SessionNotice, Watch};
use super::start::{Start, Started};
use super::store::{self, Unsent};
use super::view::SessionView;
use crate::connection::Connection;
use crate::io::Io;
use crate::keymap::{SessionStop, When};
use crate::navigation::Navigation;
use crate::notify;
use crate::query::Query;
use crate::tabs::kinds::{self, TabKind, TabPlace, TabUpdate};

type Sessions = Entity<Query<(), Vec<ActiveSession>>>;

struct Shared {
    connection: Entity<Connection>,
    io: Io,
    sessions: Sessions,
    watch: Entity<Watch>,
    drafts: Entity<Drafts>,
    navigation: WeakEntity<Navigation>,
    /// A detached session's sends, for its next tab.
    kept: RefCell<HashMap<String, Unsent>>,
}

pub struct SessionTabs(Rc<Shared>);

impl SessionTabs {
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        sessions: Sessions,
        watch: Entity<Watch>,
        drafts: Entity<Drafts>,
        navigation: WeakEntity<Navigation>,
    ) -> Self {
        Self(Rc::new(Shared {
            connection,
            io,
            sessions,
            watch,
            drafts,
            navigation,
            kept: RefCell::default(),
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

    fn close(&self, place: &TabPlace, view: &AnyView, archived: bool, cx: &mut App) {
        let Some(id) = place.spec.key.clone() else {
            return;
        };
        let tab = SessionTab::of(view).map(|tab| tab.read(cx));
        let origin = (tab.and_then(|t| t.origin))
            .or_else(|| self.0.row(&id, cx).map(|r| r.session.origin))
            .unwrap_or_default();
        let model = tab.and_then(|t| t.model.clone());
        let unsent = model.map(|m| m.update(cx, |m, _| m.take_unsent()));
        match Leave::of(origin, place.spec.adopted, archived) {
            Leave::Detach => {
                if let Some(unsent) = unsent {
                    self.0.kept.borrow_mut().insert(id, unsent);
                }
            }
            leave => {
                let kept = self.0.kept.borrow_mut().remove(&id);
                self.0.hand_back(&id, unsent.into_iter().chain(kept), cx);
                self.0.end(id, leave == Leave::Archive, cx);
            }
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

    /// An unstarted tab's start composer, or the session's; while a started session's model is
    /// built the shell keeps focus, and `build` focuses the composer after.
    fn focus(&self, view: &AnyView, window: &mut Window, cx: &mut App) -> bool {
        let Some(tab) = SessionTab::of(view) else {
            return false;
        };
        let tab = tab.read(cx);
        match (tab.view.as_ref(), tab.start.clone()) {
            (Some(view), _) => {
                let composer = view.read(cx).composer.clone();
                window.defer(cx, move |window, cx| {
                    composer.update(cx, |c, cx| c.focus(window, cx))
                });
                true
            }
            (None, Some(start)) => {
                window.defer(cx, move |window, cx| {
                    start.update(cx, |s, cx| s.focus(window, cx))
                });
                true
            }
            (None, None) => false,
        }
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        let Some(tab) = SessionTab::of(view) else {
            return Value::Null;
        };
        let tab = tab.read(cx);
        match &tab.start {
            Some(start) => start.read(cx).dump(cx),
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
    fn of(origin: SessionOrigin, adopted: bool, archived: bool) -> Self {
        match (origin, adopted, archived) {
            (SessionOrigin::Agent, _, _) => Self::Detach,
            (_, _, true) => Self::Archive,
            (_, true, false) => Self::Detach,
            (_, false, false) => Self::End,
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

    /// An ended session's undelivered sends go back to its draft, which outlives the app.
    fn hand_back(&self, id: &str, unsent: impl Iterator<Item = Unsent>, cx: &mut App) {
        let messages: Vec<_> = unsent
            .flat_map(|u| u.unechoed.into_iter().chain(u.queued))
            .collect();
        if messages.is_empty() {
            return;
        }
        let key = drafts::key(&self.connection.read(cx).target().name(), id);
        let texts: Vec<&str> = messages.iter().map(|m| m.text.as_str()).collect();
        self.drafts.update(cx, |d, _| d.hand_back(&key, &texts));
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
    /// A tab with no session yet; its first send starts one.
    start: Option<Entity<Start>>,
    _sessions: Subscription,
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
            this.build(window, cx)
        });
        let start = place.spec.key.is_none().then(|| {
            let (ws, connection, io) = (
                place.workstream.clone(),
                shared.connection.clone(),
                shared.io.clone(),
            );
            cx.new(|cx| Start::new(ws, connection, io, window, cx))
        });
        let model = (start.iter())
            .map(|start| {
                cx.subscribe_in(start, window, |this, _, started: &Started, window, cx| {
                    this.started(started.0.clone(), window, cx)
                })
            })
            .collect();
        let mut this = Self {
            shared,
            place,
            fallback,
            focus: cx.focus_handle(),
            origin: None,
            model: None,
            view: None,
            start,
            _sessions: sessions,
            _model: model,
        };
        this.build(window, cx);
        this
    }

    pub fn of(view: &AnyView) -> Option<Entity<Self>> {
        view.clone().downcast::<Self>().ok()
    }

    pub fn model(&self) -> Option<&Entity<SessionModel>> {
        self.model.as_ref()
    }

    /// The tab holds the session it started, and opens it once the row is listed.
    fn started(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.place.spec.key = Some(id.clone());
        let update = TabUpdate {
            key: Some(id),
            title: None,
        };
        kinds::update(&self.place, update, cx);
        self.shared.sessions.update(cx, |q, cx| q.invalidate(cx));
        self.build(window, cx);
    }

    /// Opens the model once the row is listed; a model whose open failed is replaced, so the
    /// list's next read retries it.
    fn build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let failed = self
            .model
            .as_ref()
            .is_some_and(|m| m.read(cx).entry().is_none() && m.read(cx).error().is_some());
        if self.model.is_some() && !failed {
            return;
        }
        let Some(id) = self.place.spec.key.clone() else {
            return;
        };
        let Some(row) = self
            .shared
            .sessions
            .read(cx)
            .current(cx)
            .and_then(|rows| rows.iter().find(|a| a.session.id == id))
            .cloned()
        else {
            return;
        };
        self.origin = Some(row.session.origin);
        let unsent = match self.model.take() {
            Some(old) => old.update(cx, |m, _| m.take_unsent()),
            None => self
                .shared
                .kept
                .borrow_mut()
                .remove(&id)
                .unwrap_or_default(),
        };
        let s = &self.shared;
        let (connection, io, watch) = (s.connection.clone(), s.io.clone(), s.watch.clone());
        let model = cx
            .new(|cx| SessionModel::open(&row, unsent, connection.clone(), io.clone(), watch, cx));
        s.watch.update(cx, |w, _| w.track(&model));
        let drafts = s.drafts.clone();
        let view =
            cx.new(|cx| SessionView::new(&row, model.clone(), connection, io, drafts, window, cx));
        self._model = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model, window, move |this, _, notice, window, cx| {
                if *notice == SessionNotice::NeedsYou {
                    this.needs_you(&row, window, cx);
                }
            }),
            // The user may have just signed in elsewhere.
            cx.observe_window_activation(window, |this, window, cx| {
                if let Some(model) = this.model.clone().filter(|_| window.is_window_active()) {
                    model.update(cx, |m, cx| m.check_auth(cx));
                }
            }),
        ];
        // Built while the shell renders, so the focus waits for the frame.
        let composer = view.read(cx).composer.clone();
        window.defer(cx, move |window, cx| {
            composer.update(cx, |c, cx| c.focus(window, cx))
        });
        self.model = Some(model);
        self.view = Some(view);
        self.start = None;
        cx.notify();
    }

    /// `maybeNotifyTransition`: only for a session out of view.
    fn needs_you(&self, row: &ActiveSession, window: &Window, cx: &App) {
        let (ws, tab) = (&self.place.workstream, self.place.tab);
        let shown =
            (self.shared.navigation.upgrade()).is_some_and(|nav| nav.read(cx).shows(ws, tab));
        if window.is_window_active() && shown {
            return;
        }
        let identifier = self.shared.connection.read(cx).identifier().to_string();
        let title = row.workstream.title.clone();
        let body = format!("{} needs you", row.session.stage.as_str());
        self.shared.io.handle().spawn_blocking(move || {
            if let Err(e) = notify::send(&identifier, &title, &body) {
                log::warn!("could not post a notification: {e}");
            }
        });
    }

    /// `session.stop`, bound only while a turn runs, as `ProjectPage` registers it.
    fn stop(&mut self, _: &SessionStop, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(model) = &self.model {
            model.update(cx, |m, cx| m.stop(cx));
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        match (&self.view, &self.model) {
            (Some(view), _) => view.read(cx).dump(cx),
            (None, Some(model)) => model.read(cx).dump(),
            (None, None) => Value::Null,
        }
    }
}

impl Render for SessionTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self
            .model
            .as_ref()
            .and_then(|m| m.read(cx).entry())
            .is_some_and(|e| store::is_busy(&e.view));
        let body = match (&self.view, &self.start) {
            (Some(view), _) => view.clone().into_any_element(),
            (None, Some(start)) => start.clone().into_any_element(),
            (None, None) => self.fallback.clone().into_any_element(),
        };
        div()
            .key_context(When::Session.context())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .when(busy, |el| el.on_action(cx.listener(Self::stop)))
            .child(body)
    }
}
