//! Sessions as `session` tabs (`tabs::kinds`): each tab builds its model and view once the
//! session's row is listed, and a closed tab's sends wait for the session's next tab.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyView, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use serde_json::Value;

use super::drafts::Drafts;
use super::model::{SessionModel, SessionNotice, Watch};
use super::store::{self, Unsent};
use super::view::SessionView;
use crate::connection::Connection;
use crate::io::Io;
use crate::keymap::{SessionStop, When};
use crate::navigation::Navigation;
use crate::notify;
use crate::query::Query;
use crate::tabs::kinds::{self, TabKind, TabPlace};

type Sessions = Entity<Query<(), Vec<ActiveSession>>>;

struct Shared {
    connection: Entity<Connection>,
    io: Io,
    sessions: Sessions,
    watch: Entity<Watch>,
    drafts: Entity<Drafts>,
    navigation: WeakEntity<Navigation>,
    /// Each closed tab's sends, which outlive its model.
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

    /// Detaches only: the session keeps running, and its sends wait for its next tab.
    fn close(&self, _: &TabPlace, view: &AnyView, _archived: bool, cx: &mut App) {
        let Some(model) = SessionTab::of(view).and_then(|tab| tab.read(cx).model.clone()) else {
            return;
        };
        let (id, unsent) = model.update(cx, |m, _| (m.id().to_string(), m.take_unsent()));
        self.0.kept.borrow_mut().insert(id, unsent);
        // The server stops counting this client a viewer of it.
        self.0.watch.update(cx, |w, _| w.schedule());
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        SessionTab::of(view).map_or(Value::Null, |tab| tab.read(cx).dump(cx))
    }
}

pub struct SessionTab {
    shared: Rc<Shared>,
    place: TabPlace,
    fallback: AnyView,
    /// A click inside the tab lands here, so it stays in the `Session` key context.
    focus: FocusHandle,
    model: Option<Entity<SessionModel>>,
    pub view: Option<Entity<SessionView>>,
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
        let mut this = Self {
            shared,
            place,
            fallback,
            focus: cx.focus_handle(),
            model: None,
            view: None,
            _sessions: sessions,
            _model: Vec::new(),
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
        let body = match &self.view {
            Some(view) => view.clone().into_any_element(),
            None => self.fallback.clone().into_any_element(),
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
