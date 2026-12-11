//! `AgentSessionsButton.tsx`, `AgentSessionsPopover.tsx` and `ArchivedSessionsList.tsx`: the
//! status bar's sessions button for the shown workstream, its current and archived lists, and
//! `view.toggleArchivedAgents`.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, list, uniform_list, AbsoluteLength, AnyElement, App, AppContext as _, Bounds,
    Context, Entity, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, ListAlignment, ListOffset, ListSizingBehavior, ListState, ParentElement as _,
    Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, WeakEntity, Window,
};
use gpui::{Anchor, Focusable as _};
use gpui_component::input::MoveDown;
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::SessionState;
use hyprlayer_models::{PtyAgent, PtyAgentState, Session};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{button as ui_button, Variant};
use hyprlayer_ui::dialog::{sized, Size as DialogSize};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::extras;
use super::widgets::{row_action, Trigger};
use crate::connection::Connection;
use crate::events::Topic;
use crate::features::terminal::TERMINAL;
use crate::io::Io;
use crate::list::{changed_span, reveal};
use crate::navigation::{Navigation, Toast, Tone};
use crate::query::{fetch, Query};
use crate::tabs::tree::TabSpec;

const ROW: &str = "agent-session-row";
/// The window header, the caret gap, the panel's header and filter rows, a margin and the bar.
const CHROME: f32 = 40. + 10. + 38. + 38. + 8. + 34.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Current,
    Archived,
}

/// `ArchivedStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Done,
    Stopped,
    Idle,
}

impl Status {
    fn of(state: Option<SessionState>) -> Self {
        match state {
            Some(SessionState::Completed) => Self::Done,
            Some(s) if hyprlayer_client::session::transcript::is_terminal(s) => Self::Stopped,
            _ => Self::Idle,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::Stopped => "Stopped",
            Self::Idle => "Idle",
        }
    }

    fn dot(self, t: Tokens) -> Hsla {
        match self {
            Self::Done => t.ok,
            Self::Stopped => t.warn,
            Self::Idle => t.ink_4,
        }
    }
}

/// One row of the current list: a session, or a running PTY agent with no tab here.
#[derive(Clone)]
enum Current {
    Session {
        session: Session,
        title: String,
        live: bool,
        local: bool,
    },
    Pty {
        agent: PtyAgent,
        title: String,
    },
}

impl Current {
    fn key(&self) -> String {
        match self {
            Self::Session { session, .. } => session.id.clone(),
            Self::Pty { agent, .. } => format!("pty:{}", agent.terminal_id),
        }
    }

    fn matches(&self, q: &str) -> bool {
        match self {
            Self::Session { session, title, .. } => {
                title.to_lowercase().contains(q)
                    || session
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.to_lowercase().contains(q))
                    || stage_label(session.stage).to_lowercase().contains(q)
            }
            Self::Pty { agent, title } => {
                title.to_lowercase().contains(q) || agent.engine_id.to_lowercase().contains(q)
            }
        }
    }
}

/// `ArchivedRow`: the server's archived session, this device's archived tab, or both.
#[derive(Clone)]
struct Archived {
    key: String,
    title: String,
    model: String,
    status: Status,
    archived_at: Option<f64>,
    tab: Option<u32>,
    session: Option<String>,
}

pub(crate) use crate::format::{session_title, stage_label};

/// `harnessOption(...).label`.
use crate::format::{compact_age, harness_name as harness_label};

type Sessions = Entity<Query<String, Vec<Session>>>;
type Ptys = Entity<Query<(), Vec<PtyAgent>>>;

pub struct AgentSessions {
    connection: Entity<Connection>,
    io: Io,
    nav: WeakEntity<Navigation>,
    open: bool,
    view: View,
    workstream: Option<String>,
    sessions: Option<Sessions>,
    ptys: Option<Ptys>,
    filter: Option<Entity<InputState>>,
    /// The row the keys are on; `None` while the filter has them.
    cursor: Option<String>,
    /// `active`: the row Down from the filter goes back to, kept across a filter change.
    active: usize,
    rows_focus: FocusHandle,
    current_list: ListState,
    current_keys: RefCell<Vec<String>>,
    archived_scroll: UniformListScrollHandle,
    #[cfg(test)]
    built_current: Rc<Cell<usize>>,
    #[cfg(test)]
    built_archived: Rc<Cell<usize>>,
    #[cfg(test)]
    current_list_height: Rc<Cell<Pixels>>,
    #[cfg(test)]
    test_current: Option<Vec<Current>>,
    #[cfg(test)]
    test_archived: Option<Vec<Archived>>,
    #[cfg(test)]
    placeholder_updates: usize,
    #[cfg(test)]
    last_placeholder: Option<&'static str>,
    #[cfg(test)]
    follow_calls: usize,
    _filter: Option<Subscription>,
    _follow: Vec<Subscription>,
}

impl AgentSessions {
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        nav: WeakEntity<Navigation>,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = vec![cx.observe(&connection, |this, c, cx| {
            // Closed while disconnected: it needs the server.
            if this.open && c.read(cx).client().is_none() {
                this.close(cx);
            }
        })];
        Self {
            connection,
            io,
            nav,
            open: false,
            view: View::Current,
            workstream: None,
            sessions: None,
            ptys: None,
            filter: None,
            cursor: None,
            active: 0,
            rows_focus: cx.focus_handle(),
            current_list: ListState::new(0, ListAlignment::Top, gpui::px(200.)),
            current_keys: RefCell::new(Vec::new()),
            archived_scroll: UniformListScrollHandle::new(),
            #[cfg(test)]
            built_current: Rc::default(),
            #[cfg(test)]
            built_archived: Rc::default(),
            #[cfg(test)]
            current_list_height: Rc::new(Cell::new(gpui::px(-1.))),
            #[cfg(test)]
            test_current: None,
            #[cfg(test)]
            test_archived: None,
            #[cfg(test)]
            placeholder_updates: 0,
            #[cfg(test)]
            last_placeholder: None,
            #[cfg(test)]
            follow_calls: 0,
            _filter: None,
            _follow: follow,
        }
    }

    /// The list is one workstream's; switching or leaving closes it.
    fn follow(&mut self, workstream: Option<&str>, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.follow_calls += 1;
        }
        if self.workstream.as_deref() == workstream {
            return;
        }
        self.workstream = workstream.map(str::to_string);
        self.open = false;
        self._follow.truncate(1);
        (self.sessions, self.ptys) = match workstream {
            None => (None, None),
            Some(ws) => {
                let shared = cx.try_global::<crate::services::Services>().cloned();
                let sessions: Sessions = match &shared {
                    Some(s) => s.workstream_sessions(ws, cx),
                    None => {
                        let (connection, io) = (self.connection.clone(), self.io.clone());
                        let scope_ws = ws.to_string();
                        cx.new(|cx| {
                            Query::new(
                                ws.to_string(),
                                &[Topic::Sessions],
                                fetch(|c: Arc<RpcClient>, ws: String| async move {
                                    c.list_sessions(ws).await
                                }),
                                connection,
                                io,
                                cx,
                            )
                            .with_scope(crate::events::for_workstream(scope_ws))
                        })
                    }
                };
                let ptys: Ptys = match &shared {
                    Some(s) => s.ptys.clone(),
                    None => {
                        let (connection, io) = (self.connection.clone(), self.io.clone());
                        cx.new(|cx| {
                            Query::new(
                                (),
                                &[Topic::PtyAgents],
                                fetch(|c: Arc<RpcClient>, ()| async move {
                                    c.list_pty_agents(None).await
                                }),
                                connection,
                                io,
                                cx,
                            )
                        })
                    }
                };
                self._follow
                    .push(cx.observe(&sessions, |_, _, cx| cx.notify()));
                self._follow.push(cx.observe(&ptys, |_, _, cx| cx.notify()));
                (Some(sessions), Some(ptys))
            }
        };
        cx.notify();
    }

    fn set_open(&mut self, open: bool, view: View, window: &mut Window, cx: &mut Context<Self>) {
        // `follow` and `close` shut it without a window, so the filter clears on the next open too.
        let opening = open && !self.open;
        let view_changed = self.view != view;
        self.open = open;
        self.cursor = None;
        self.active = 0;
        self.view = view;
        if !open || opening {
            self.clear_filter(window, cx);
            self.current_list.scroll_to(ListOffset::default());
            self.archived_scroll = UniformListScrollHandle::new();
        }
        // `usePtyAgents`: an unhooked agent publishes no change, so each open re-reads.
        if let (true, Some(ptys)) = (opening, &self.ptys) {
            ptys.update(cx, |q, cx| q.invalidate(cx));
        }
        if open {
            let created = self.ensure_filter(window, cx);
            if view_changed && !created {
                self.sync_placeholder(window, cx);
            }
            if let Some(filter) = &self.filter {
                filter.read(cx).focus_handle(cx).focus(window, cx);
            }
            if let Some(nav) = self.nav.upgrade() {
                nav.update(cx, |n, cx| {
                    n.status_open = false;
                    cx.notify();
                });
            }
        } else if view_changed {
            self.sync_placeholder(window, cx);
        }
        cx.notify();
    }

    fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        self.view = view;
        self.sync_placeholder(window, cx);
        cx.notify();
    }

    fn placeholder_for(view: View) -> &'static str {
        match view {
            View::Current => "Filter by title or prompt",
            View::Archived => "Filter by name or model",
        }
    }

    fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(filter) = &self.filter {
            let placeholder = Self::placeholder_for(self.view);
            filter.update(cx, |f, cx| f.set_placeholder(placeholder, window, cx));
            #[cfg(test)]
            {
                self.placeholder_updates += 1;
                self.last_placeholder = Some(placeholder);
            }
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(filter) = &self.filter {
            filter.update(cx, |f, cx| f.set_value("", window, cx));
        }
    }

    /// ⌘⇧A: straight to the archive, or closes it when it is already showing.
    fn toggle_archived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.open && self.view == View::Archived;
        self.set_open(!shown, View::Archived, window, cx);
    }

    fn query(&self, cx: &App) -> String {
        self.filter
            .as_ref()
            .map(|f| f.read(cx).value().trim().to_lowercase())
            .unwrap_or_default()
    }

    fn sessions<'a>(&self, cx: &'a App) -> &'a [Session] {
        self.sessions
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .map_or(&[], Vec::as_slice)
    }

    /// The workstream's sessions, for the tab strip's spawned-by badge.
    pub(super) fn listed<'a>(&self, workstream: &str, cx: &'a App) -> Option<&'a [Session]> {
        (self.workstream.as_deref() == Some(workstream)).then(|| self.sessions(cx))
    }

    fn count(&self, cx: &App) -> usize {
        self.sessions(cx)
            .iter()
            .filter(|s| s.archived_at.is_none())
            .count()
    }

    fn current(&self, cx: &App) -> Vec<Current> {
        #[cfg(test)]
        if let Some(rows) = &self.test_current {
            return rows.clone();
        }
        let Some((ws, nav)) = self.workstream.as_deref().zip(self.nav.upgrade()) else {
            return Vec::new();
        };
        let nav = nav.read(cx);
        let tabs = nav.state.tabs.get(ws);
        let keys: Vec<&str> = tabs
            .into_iter()
            .flat_map(|t| t.tabs.iter().filter_map(|t| t.spec.key.as_deref()))
            .collect();
        let live: Vec<String> = nav
            .sessions
            .read(cx)
            .last()
            .map(|rows| rows.iter().map(|a| a.session.id.clone()).collect())
            .unwrap_or_default();
        let multiplexer = nav.app_settings(cx).is_some_and(|s| s.multiplexer.enabled);
        let bound = |terminal: &str| {
            keys.iter()
                .any(|k| k.rsplit_once('@').is_some_and(|(_, id)| id == terminal))
        };
        let ws = self.workstream.as_deref();
        // PTY agents lead: they are running and have no start time to sort by.
        let ptys = self
            .ptys
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .into_iter()
            .flatten()
            .filter(|a| {
                multiplexer
                    && ws == Some(a.workstream_id.as_str())
                    && a.state != PtyAgentState::Exited
                    && !bound(&a.terminal_id)
            })
            .map(|a| Current::Pty {
                title: a.title.clone().unwrap_or_else(|| a.engine_id.clone()),
                agent: a.clone(),
            });
        let mut sessions: Vec<&Session> = self
            .sessions(cx)
            .iter()
            .filter(|s| s.archived_at.is_none())
            .collect();
        sessions.sort_by(|a, b| b.started_at.total_cmp(&a.started_at));
        ptys.chain(sessions.into_iter().map(|s| Current::Session {
            title: session_title(s),
            live: live.contains(&s.id),
            local: keys.contains(&s.id.as_str()),
            session: s.clone(),
        }))
        .collect()
    }

    /// A tab still archived here shows even when the server never heard of its archive.
    fn archived(&self, cx: &App) -> Vec<Archived> {
        #[cfg(test)]
        if let Some(rows) = &self.test_archived {
            return rows.clone();
        }
        let Some((ws, nav)) = self.workstream.as_deref().zip(self.nav.upgrade()) else {
            return Vec::new();
        };
        let sessions = self.sessions(cx);
        let local = nav
            .read(cx)
            .state
            .tabs
            .get(ws)
            .map(|t| t.archived.clone())
            .unwrap_or_default();
        let by_id = |id: &str| sessions.iter().find(|s| s.id == id);
        let model = |s: &Session| {
            s.model
                .clone()
                .unwrap_or_else(|| harness_label(s.harness).to_string())
        };
        let tabs = local.iter().map(|a| {
            let session = a.spec.key.as_deref().and_then(by_id);
            let engine = a.spec.key.as_deref().and_then(|k| {
                k.strip_prefix("agent:")
                    .map(|e| e.split('@').next().unwrap_or(e).to_string())
            });
            Archived {
                key: format!("tab:{}", a.id),
                title: session.map_or_else(|| a.spec.title.clone(), session_title),
                model: session.map(model).or(engine).unwrap_or_default(),
                status: Status::of(session.map(|s| s.state)),
                archived_at: session.and_then(|s| s.archived_at),
                tab: Some(a.id),
                session: session.map(|s| s.id.clone()),
            }
        });
        let claimed: Vec<&str> = local.iter().filter_map(|a| a.spec.key.as_deref()).collect();
        let server = sessions
            .iter()
            .filter(|s| s.archived_at.is_some() && !claimed.contains(&s.id.as_str()))
            .map(|s| Archived {
                key: format!("session:{}", s.id),
                title: session_title(s),
                model: model(s),
                status: Status::of(Some(s.state)),
                archived_at: s.archived_at,
                tab: None,
                session: Some(s.id.clone()),
            });
        let mut rows: Vec<Archived> = tabs.chain(server).collect();
        rows.sort_by(|a, b| {
            b.archived_at
                .unwrap_or_default()
                .total_cmp(&a.archived_at.unwrap_or_default())
        });
        rows
    }

    fn refresh(&self, cx: &mut Context<Self>) {
        if let Some(q) = &self.sessions {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    /// `setSessionArchived` and `deleteServerSession`: each re-reads the list after.
    fn call(
        &self,
        what: &'static str,
        run: impl FnOnce(
                Arc<RpcClient>,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<(), WireError>> + Send>,
            > + Send
            + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let done = self.io.spawn(run(client));
        cx.spawn(async move |this, cx| {
            let result = done.await;
            let _ = this.update(cx, |this, cx| {
                if !matches!(result, Ok(Ok(()))) {
                    log::warn!("agent sessions: {what} failed");
                    if let Some(nav) = this.nav.upgrade() {
                        nav.update(cx, |n, cx| {
                            let toast = Toast::new(what, Tone::Bad);
                            n.show_toast(toast, cx)
                        });
                    }
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn archive(&mut self, id: String, cx: &mut Context<Self>) {
        self.call(
            "Couldn't archive the agent",
            move |c| Box::pin(async move { c.set_session_archived(id, true).await }),
            cx,
        );
    }

    /// `restoreArchivedRow`: an archived tab comes back as it was; a server row opens a tab.
    fn restore(&mut self, row: &Archived, cx: &mut Context<Self>) {
        self.open = false;
        let (Some(ws), Some(nav)) = (self.workstream.clone(), self.nav.upgrade()) else {
            return;
        };
        if let Some(id) = row.session.clone() {
            self.call(
                "Couldn't restore the agent",
                move |c| Box::pin(async move { c.set_session_archived(id, false).await }),
                cx,
            );
        }
        let (tab, session, title) = (row.tab, row.session.clone(), row.title.clone());
        nav.update(cx, |n, cx| {
            match (tab, session) {
                (Some(tab), _) => {
                    n.tabs(&ws).unarchive(tab);
                }
                (None, Some(session)) => n.select_agent_tab(&ws, &session, &title, cx),
                (None, None) => {}
            }
            n.save();
            cx.notify();
        });
        cx.notify();
    }

    /// `deleteArchivedRow`; a tab archived before server archiving existed is archived first.
    fn delete(&mut self, row: &Archived, cx: &mut Context<Self>) {
        if let (Some(tab), Some(ws), Some(nav)) =
            (row.tab, self.workstream.clone(), self.nav.upgrade())
        {
            nav.update(cx, |n, cx| {
                n.tabs(&ws).archived.retain(|a| a.id != tab);
                n.save();
                cx.notify();
            });
        }
        if let Some(id) = row.session.clone() {
            self.call(
                "Couldn't delete the agent",
                move |c| {
                    Box::pin(async move {
                        c.set_session_archived(id.clone(), true).await?;
                        c.delete_session(id).await
                    })
                },
                cx,
            );
        }
    }

    fn open_current(&mut self, row: &Current, cx: &mut Context<Self>) {
        self.open = false;
        let (Some(ws), Some(nav)) = (self.workstream.clone(), self.nav.upgrade()) else {
            return;
        };
        match row {
            Current::Session { session, title, .. } => {
                let (id, title) = (session.id.clone(), title.clone());
                nav.update(cx, |n, cx| n.select_agent_tab(&ws, &id, &title, cx));
            }
            Current::Pty { agent, title } => {
                let spec = TabSpec {
                    kind: TERMINAL.into(),
                    key: Some(format!("attach@{}", agent.terminal_id)),
                    title: title.clone(),
                    adopted: true,
                    origin: None,
                    ..Default::default()
                };
                nav.update(cx, |n, cx| {
                    n.open_tab(&ws, spec, cx);
                });
            }
        }
        cx.notify();
    }

    fn visible(&self, cx: &App) -> Vec<Current> {
        let q = self.query(cx);
        (self.current(cx).into_iter())
            .filter(|r| q.is_empty() || r.matches(&q))
            .collect()
    }

    /// `onSearchKey`: Down from the filter takes the active row, clamped to what still shows.
    fn enter_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let rows = match self.view {
            View::Current => self.visible(cx),
            _ => Vec::new(),
        };
        let Some(at) = rows.len().checked_sub(1).map(|last| self.active.min(last)) else {
            return false;
        };
        self.active = at;
        self.cursor = Some(rows[at].key());
        reveal(&self.current_list, at);
        self.rows_focus.focus(window, cx);
        cx.notify();
        true
    }

    /// `onRowKey`: arrows walk without wrapping, Up from the first gives the filter back.
    fn row_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let rows = self.visible(cx);
        let at = (self.cursor.as_ref()).and_then(|c| rows.iter().position(|r| r.key() == *c));
        let Some(at) = at else {
            return false;
        };
        match key {
            "enter" => self.open_current(&rows[at], cx),
            "up" if at == 0 => {
                self.cursor = None;
                if let Some(filter) = &self.filter {
                    filter.read(cx).focus_handle(cx).focus(window, cx);
                }
            }
            _ => match popover::roving_step(at, rows.len(), key) {
                Some(to) => {
                    self.active = to;
                    self.cursor = Some(rows[to].key());
                    reveal(&self.current_list, to);
                }
                None => return false,
            },
        }
        cx.notify();
        true
    }

    /// Creates the filter input on first open (outside `render`), setting the current view's
    /// placeholder once. Returns `true` when freshly constructed.
    fn ensure_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.filter.is_some() {
            return false;
        }
        let placeholder = Self::placeholder_for(self.view);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        #[cfg(test)]
        {
            self.placeholder_updates += 1;
            self.last_placeholder = Some(placeholder);
        }
        self._filter = Some(cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.cursor = None;
                cx.notify();
            }
        }));
        self.filter = Some(filter);
        true
    }
}

fn sessions_entity(cx: &App) -> Option<Entity<AgentSessions>> {
    extras(cx).map(|e| e.sessions.clone())
}

/// Syncs `AgentSessions` to the active workstream on route transitions (outside `render`).
pub fn follow(workstream: Option<&str>, cx: &mut App) {
    if let Some(s) = sessions_entity(cx) {
        s.update(cx, |s, cx| s.follow(workstream, cx));
    }
}

/// `view.toggleArchivedAgents`, from the workstream page's key context.
pub fn toggle_archived(window: &mut Window, cx: &mut App) {
    if let Some(s) = sessions_entity(cx) {
        s.update(cx, |s, cx| {
            if s.workstream.is_some() {
                s.toggle_archived(window, cx);
            }
        });
    }
}

/// A palette or overlay opening closes it, as Root does in the webview.
pub fn close(cx: &mut App) {
    if let Some(s) = sessions_entity(cx) {
        s.update(cx, |s, cx| s.close(cx));
    }
}

/// The shown workstream's PTY agent on `terminal`, with what its CLI reported.
pub(super) fn pty_agent(workstream: &str, terminal: &str, cx: &App) -> Option<PtyAgent> {
    let s = sessions_entity(cx)?;
    let s = s.read(cx);
    (s.workstream.as_deref() == Some(workstream))
        .then(|| {
            s.ptys
                .as_ref()?
                .read(cx)
                .last()?
                .iter()
                .find(|a| a.workstream_id == workstream && a.terminal_id == terminal)
                .cloned()
        })
        .flatten()
}

/// The workstream's sessions, for the tab strip's spawned-by badge.
pub(super) fn listed(workstream: &str, cx: &App) -> Option<Vec<Session>> {
    let s = sessions_entity(cx)?;
    s.read(cx).listed(workstream, cx).map(<[Session]>::to_vec)
}

fn segmented(
    view: View,
    current: usize,
    archived: usize,
    me: &WeakEntity<AgentSessions>,
    cx: &App,
) -> impl IntoElement {
    let counted = |label: &str, n: usize| match n {
        0 => label.to_string(),
        n => format!("{label} {n}"),
    };
    let segment = |id: &'static str, label: String, which: View| {
        let me = me.clone();
        hyprlayer_ui::segmented::Segment {
            id: id.into(),
            label: label.into(),
            on: view == which,
            disabled: false,
            on_click: Some(Box::new(move |_, window, cx| {
                let _ = me.update(cx, |s, cx| s.set_view(which, window, cx));
            })),
        }
    };
    hyprlayer_ui::segmented::pill_row(
        vec![
            segment(
                "sessions-view:current",
                counted("Current", current),
                View::Current,
            ),
            segment(
                "sessions-view:archived",
                counted("Archived", archived),
                View::Archived,
            ),
        ],
        false,
        cx,
    )
}

fn empty(text: impl IntoElement, t: Tokens) -> gpui::Div {
    div()
        .border_t_1()
        .border_color(t.edge_2)
        .px(zpx(12.))
        .py(zpx(24.))
        .flex()
        .justify_center()
        .gap(zpx(4.))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(text)
}

fn row_shell(id: String, t: Tokens) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .group(ROW)
        .relative()
        .flex()
        .items_center()
        .gap(zpx(11.))
        .border_t_1()
        .border_color(t.edge_2)
        .px(zpx(14.))
        .py(zpx(10.))
        .hover(move |s| s.bg(t.panel_2))
}

/// `AgentStateDot` over `toAgentState`; `--color-working` is the info blue.
fn agent_dot(agent: &PtyAgent, t: Tokens) -> Hsla {
    match agent.state {
        PtyAgentState::Working => t.info,
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => t.warn,
        PtyAgentState::Idle if agent.last_reply.is_some() => t.ok,
        _ => t.ink_dim.opacity(0.5),
    }
}

fn dot(color: Hsla) -> impl IntoElement {
    hyprlayer_ui::dot::dot(color, 7.)
}

fn titled(title: String, meta: Option<String>, t: Tokens) -> impl IntoElement {
    div()
        .min_w_0()
        .flex_1()
        .child(
            div()
                .truncate()
                .typed(Type::Meta)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .group_hover(ROW, |s| s.font_weight(FontWeight::SEMIBOLD))
                .child(title),
        )
        .children(meta.map(|m| {
            div()
                .mt(zpx(2.))
                .truncate()
                .typed(Type::Meta)
                .tabular()
                .text_color(t.ink_dim)
                .child(m)
        }))
}

/// The row's hover actions sit over its right end, so the row lays out as it does unhovered.
fn hover_actions(actions: Vec<AnyElement>, t: Tokens) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(zpx(14.))
        .flex()
        .items_center()
        .gap(zpx(6.))
        .pl(zpx(8.))
        .bg(t.panel_2)
        .opacity(0.)
        .group_hover(ROW, |s| s.opacity(1.))
        .children(actions)
}

fn no_matches(q: &str, me: &WeakEntity<AgentSessions>, t: Tokens) -> impl IntoElement {
    let me = me.clone();
    empty(
        div()
            .flex()
            .gap(zpx(4.))
            .child(format!("No matches for \"{q}\""))
            .child(
                div()
                    .id("sessions-filter-clear")
                    .cursor_pointer()
                    .text_color(t.ink)
                    .hover(|s| s.underline())
                    .on_click(move |_, window, cx| {
                        let _ = me.update(cx, |s, cx| {
                            s.clear_filter(window, cx);
                            cx.notify();
                        });
                    })
                    .child("Clear"),
            ),
        t,
    )
}

fn confirm_delete(
    title: String,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = Rc::new(on_confirm);
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let t = tokens(cx);
        let go = on_confirm.clone();
        sized(dialog, DialogSize::Md, window)
            .title(hyprlayer_ui::dialog::title(format!("Delete {title}?")))
            .child(div().typed(Type::Body).text_color(t.ink_2).child(
                "It is removed from this workstream on every device and can't be restored. \
                     Its branch and worktree belong to the workstream and stay put.",
            ))
            .footer(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(
                        ui_button("dialog-cancel", "Cancel", Variant::Subtle, cx)
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(tracked(
                        "archived-delete-confirm",
                        ui_button("archived-delete-confirm", "Delete", Variant::Danger, cx)
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                go(w, cx);
                            }),
                    )),
            )
    });
}

fn row_min_height(row: &Current, rem: Pixels) -> Pixels {
    let line = Type::Meta
        .line_height()
        .to_pixels(AbsoluteLength::Pixels(gpui::px(0.)), rem);
    let pad = zpx(20.).to_pixels(rem) + gpui::px(1.);
    match row {
        Current::Session { .. } => pad + zpx(2.).to_pixels(rem) + line * 2.,
        Current::Pty { .. } => pad + line,
    }
}

fn render_current_row(
    row: &Current,
    cursor: Option<&str>,
    row_me: &WeakEntity<AgentSessions>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let key = row.key();
    let me_open = row_me.clone();
    let id = format!("sessions:{key}");
    let focused = cursor == Some(key.as_str());
    let el = (row_shell(id.clone(), t).cursor_pointer()).when(focused, |el| el.bg(t.panel_2));
    let el = match row {
        Current::Session {
            session,
            title,
            live,
            local,
        } => {
            let meta = [
                stage_label(session.stage).to_string(),
                harness_label(session.harness).to_string(),
                compact_age(session.started_at),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            let archivable = !local && !session.working;
            let archive = archivable.then(|| {
                let (me, sid) = (row_me.clone(), session.id.clone());
                row_action(
                    format!("sessions-archive:{}", session.id),
                    "Archive",
                    false,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = me.update(cx, |s, cx| s.archive(sid.clone(), cx));
                })
                .into_any_element()
            });
            el.child(dot(if *live {
                t.ok
            } else {
                gpui::transparent_black()
            }))
            .child(titled(title.clone(), Some(meta), t))
            .when(*local, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child("Open"),
                )
            })
            .when_some(archive, |el, a| el.child(hover_actions(vec![a], t)))
        }
        Current::Pty { agent, title } => {
            el.child(dot(agent_dot(agent, t)))
                .child(titled(title.clone(), None, t))
        }
    };
    let click_row = row.clone();
    tracked(
        id,
        el.on_click(move |_, _, cx| {
            let _ = me_open.update(cx, |s, cx| s.open_current(&click_row, cx));
        }),
    )
    .into_any_element()
}

impl AgentSessions {
    fn render_current(&self, me: &WeakEntity<Self>, window: &mut Window, cx: &App) -> AnyElement {
        let t = tokens(cx);
        if self.current(cx).is_empty() {
            return empty("No agent sessions.", t).into_any_element();
        }
        let visible = self.visible(cx);
        if visible.is_empty() {
            return no_matches(&self.query(cx), me, t).into_any_element();
        }
        let keys: Vec<String> = visible.iter().map(Current::key).collect();
        {
            let mut prev = self.current_keys.borrow_mut();
            if let Some((range, count)) = changed_span(&prev, &keys) {
                self.current_list.splice(range, count);
                *prev = keys;
            }
        }
        let rem = window.rem_size();
        let max_h = (window.viewport_size().height - zpx(CHROME).to_pixels(rem)).max(gpui::px(0.));
        let min_total = visible
            .iter()
            .fold(gpui::px(0.), |acc, row| acc + row_min_height(row, rem));
        let cursor = self.cursor.clone();
        let row_me = me.clone();
        #[cfg(test)]
        let built = self.built_current.clone();
        // `ListSizingBehavior::Infer` only measures up to `2 * overdraw` on its first frame, which
        // undershoots `max_h` on tall viewports and grows on frame 2. Fix the height at `max_h`
        // once the rows are guaranteed to overflow, and let short lists size directly.
        let rows = if min_total >= max_h {
            let visible = Rc::new(visible);
            list(self.current_list.clone(), move |ix, _window, cx| {
                let Some(row) = visible.get(ix) else {
                    return div().into_any_element();
                };
                #[cfg(test)]
                built.set(built.get() + 1);
                render_current_row(row, cursor.as_deref(), &row_me, cx)
            })
            .w_full()
            .h(max_h)
            .into_any_element()
        } else {
            div()
                .id("sessions-current-short")
                .w_full()
                .max_h(max_h)
                .overflow_y_scroll()
                .children(visible.iter().map(|row| {
                    #[cfg(test)]
                    built.set(built.get() + 1);
                    render_current_row(row, cursor.as_deref(), &row_me, cx)
                }))
                .into_any_element()
        };
        let keys = me.clone();
        let container = div()
            .id("sessions-list")
            .relative()
            .track_focus(&self.rows_focus)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if m.control || m.platform || m.alt {
                    return;
                }
                let key = e.keystroke.key.as_str();
                if (keys.update(cx, |s, cx| s.row_key(key, window, cx))).unwrap_or(false) {
                    cx.stop_propagation();
                }
            })
            .child(rows);
        #[cfg(test)]
        let container = {
            let height = self.current_list_height.clone();
            container.child(
                canvas(
                    move |bounds, _, _| height.set(bounds.size.height),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        container.into_any_element()
    }

    fn render_archived(&self, me: &WeakEntity<Self>, window: &mut Window, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let rows = self.archived(cx);
        let q = self.query(cx);
        if rows.is_empty() {
            return empty("No archived sessions.", t).into_any_element();
        }
        let visible: Vec<Archived> = rows
            .into_iter()
            .filter(|r| {
                q.is_empty()
                    || r.title.to_lowercase().contains(&q)
                    || r.model.to_lowercase().contains(&q)
            })
            .collect();
        if visible.is_empty() {
            return no_matches(&q, me, t).into_any_element();
        }
        let count = visible.len();
        let visible = Rc::new(visible);
        let row_me = me.clone();
        #[cfg(test)]
        let built = self.built_archived.clone();
        let max_h = window.viewport_size().height - zpx(CHROME).to_pixels(window.rem_size());
        // Taffy sizes the panel's column from its items' flex bases, which ignore `max_h`: as the
        // panel's own child, the list's basis (every row) stretched the panel to the window.
        // This box's basis is its capped content.
        let list = uniform_list(
            "archived-list",
            count,
            move |range: Range<usize>, _window, cx| {
                let t = tokens(cx);
                #[cfg(test)]
                built.set(built.get() + range.len());
                range
                    .filter_map(|ix| visible.get(ix))
                    .map(|row| {
                        let row = Rc::new(row.clone());
                        let meta = [
                            row.model.clone(),
                            row.archived_at.map(compact_age).unwrap_or_default(),
                        ]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                        let (restore_me, restore_row) = (row_me.clone(), row.clone());
                        let restore = row_action(
                            format!("archived-restore:{}", row.key),
                            "Restore",
                            false,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            let _ = restore_me.update(cx, |s, cx| s.restore(&restore_row, cx));
                        })
                        .into_any_element();
                        let (delete_me, delete_row) = (row_me.clone(), row.clone());
                        let delete =
                            row_action(format!("archived-delete:{}", row.key), "Delete", true, cx)
                                .on_click(move |_, window, cx| {
                                    let (me, row) = (delete_me.clone(), delete_row.clone());
                                    confirm_delete(row.title.clone(), window, cx, move |_, cx| {
                                        let _ = me.update(cx, |s, cx| s.delete(&row, cx));
                                    });
                                })
                                .into_any_element();
                        let id = format!("archived:{}", row.key);
                        tracked(
                            id.clone(),
                            row_shell(id, t)
                                .child(dot(row.status.dot(t)))
                                .child(titled(row.title.clone(), Some(meta), t))
                                .child(hover_actions(vec![restore, delete], t)),
                        )
                        .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .w_full()
        .min_h_0()
        .track_scroll(&self.archived_scroll);
        div()
            .w_full()
            .max_h(max_h)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(list)
            .into_any_element()
    }

    fn panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let me = cx.weak_entity();
        let current = self.current(cx).len();
        let archived = self.archived(cx).len();
        let list = match self.view {
            View::Current => self.render_current(&me, window, cx),
            View::Archived => self.render_archived(&me, window, cx),
        };
        tracked(
            "sessions-popover",
            div()
                .relative()
                // `w-[440px]` inside the popover's border; portaled in the webview, so no tabular digits.
                .w(zpx(438.))
                .font_features(gpui::FontFeatures::default())
                .flex()
                .flex_col()
                .child(
                    // Flex, so the segments hug their labels like Tauri's `inline-flex`.
                    div()
                        .flex()
                        .px(zpx(12.))
                        .pb(zpx(10.))
                        .pt(zpx(12.))
                        .child(segmented(self.view, current, archived, &me, cx)),
                )
                .child(
                    div()
                        .px(zpx(12.))
                        .pb(zpx(10.))
                        // Ahead of the input's own MoveDown, which a single line has no use for.
                        .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                            if !this.enter_rows(window, cx) {
                                cx.propagate();
                            }
                        }))
                        .child(tracked(
                            "sessions-filter",
                            div()
                                .relative()
                                .h(zpx(28.))
                                .flex()
                                .items_center()
                                .gap(zpx(6.))
                                .pl(zpx(8.))
                                .pr(zpx(8.))
                                .rounded(zpx(3.))
                                .border_1()
                                .border_color(t.edge)
                                .bg(t.surface)
                                .typed(Type::Ui)
                                .child(
                                    div()
                                        .text_color(t.ink_dim)
                                        .child(icon(Key::Search, Size::Sm)),
                                )
                                .child(div().flex_1().min_w_0().when_some(
                                    self.filter.as_ref(),
                                    |el, filter| {
                                        el.child(
                                            Input::new(filter)
                                                .appearance(false)
                                                .placeholder_alpha(1.0)
                                                .typed(Type::Ui)
                                                .px(zpx(0.)),
                                        )
                                    },
                                )),
                        )),
                )
                .child(list),
        )
        .into_any_element()
    }
}

/// The status bar's sessions button and its popover, flush left of Server; `None` off a workstream.
pub fn button(workstream: Option<&str>, cx: &mut Context<Navigation>) -> Option<AnyElement> {
    let entity = sessions_entity(cx)?;
    workstream?;
    let t = tokens(cx);
    let (open, count, live) = {
        let s = entity.read(cx);
        (
            s.open,
            s.count(cx),
            s.connection.read(cx).client().is_some(),
        )
    };
    let shown = open && live;
    let anchor: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let measured = anchor.clone();
    let trigger = tracked(
        "status-sessions",
        div()
            .id("status-sessions")
            .relative()
            .h(zpx(24.))
            .min_w(zpx(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(zpx(4.))
            .rounded(zpx(3.))
            .px(zpx(4.))
            .cursor_pointer()
            .text_color(t.ink_dim)
            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
            .when(shown, |el| el.bg(t.edge.opacity(0.6)).text_color(t.ink))
            .child(icon(Key::Sessions, Size::Xs))
            .when(count > 0, |el| {
                el.child(div().tabular().child(count.to_string()))
            })
            .child(
                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            ),
    );
    let (toggle, content) = (entity.downgrade(), entity.downgrade());
    let menu = popover("agent-sessions")
        .anchor(Anchor::BottomLeft)
        .offset(gpui::px(10.))
        .open(shown)
        .on_open_change(move |open, window, cx| {
            let _ = toggle.update(cx, |s, cx| s.set_open(*open, View::Current, window, cx));
        })
        .appearance(false)
        .trigger(Trigger(trigger, shown))
        .content(move |_, window, cx| match content.upgrade() {
            Some(s) => {
                let body = s.update(cx, |s, cx| s.panel(window, cx));
                let t = tokens(cx);
                div()
                    .relative()
                    .child(popover::panel(cx).p_0().child(body))
                    .child(popover::caret_below(anchor.clone(), t.panel, t.edge))
                    .into_any_element()
            }
            None => div().into_any_element(),
        });
    Some(menu.into_any_element())
}

pub fn dump(cx: &App) -> Value {
    let Some(entity) = sessions_entity(cx) else {
        return Value::Null;
    };
    let s = entity.read(cx);
    let mut dump = json!({
        "open": s.open,
        "view": format!("{:?}", s.view).to_lowercase(),
        "workstream": s.workstream,
        "current": s.current(cx).iter().map(|r| match r {
            Current::Session { session, live, local, .. } => json!({
                "key": session.id,
                "live": live,
                "open": local,
                "archivable": !local && !session.working,
            }),
            Current::Pty { agent, .. } => json!({ "key": format!("pty:{}", agent.terminal_id) }),
        }).collect::<Vec<_>>(),
        "archived": s.archived(cx).iter().map(|r| json!({
            "key": r.key,
            "status": r.status.label(),
        })).collect::<Vec<_>>(),
    });
    // Only rows holding the keys say so, so every other dump reads as before.
    if let (Some(cursor), Some(fields)) = (&s.cursor, dump.as_object_mut()) {
        fields.insert("cursor".into(), cursor.clone().into());
    }
    dump
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, Pixels, Render, TestAppContext};

    use hyprlayer_core::{Harness, Stage};
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct PanelHost(Entity<AgentSessions>);
    impl Render for PanelHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = self.0.update(cx, |s, cx| s.panel(window, cx));
            // `items_start` keeps the panel at its intrinsic height, matching the popover shell.
            div().size_full().flex().items_start().child(body)
        }
    }

    fn make_current(n: usize) -> Vec<Current> {
        (0..n)
            .map(|i| Current::Session {
                session: Session {
                    id: format!("sess-{i:03}"),
                    workstream_id: "ws-1".into(),
                    stage: Stage::Implement,
                    harness: Harness::Claude,
                    provider_session_id: None,
                    cwd: "/tmp".into(),
                    state: SessionState::Completed,
                    model: Some("claude-sonnet".into()),
                    cost_usd: None,
                    started_at: 1_760_000_000_000.0 - (i as f64) * 60_000.0,
                    ended_at: None,
                    exit_summary: None,
                    title: Some(format!("Session {i}")),
                    preview: None,
                    archived_at: None,
                    working: false,
                    last_active_at: None,
                    goal: None,
                    origin: Default::default(),
                    parent_session_id: None,
                    effort: None,
                    requested_permission_mode: None,
                    permission_mode: None,
                    lead: false,
                },
                title: format!("Session {i}"),
                live: i < 3,
                local: i == 0,
            })
            .collect()
    }

    fn make_archived(n: usize) -> Vec<Archived> {
        (0..n)
            .map(|i| Archived {
                key: format!("arch-{i:03}"),
                title: format!("Archived {i}"),
                model: "claude-sonnet".into(),
                status: Status::Done,
                archived_at: Some(1_760_000_000_000.0 - (i as f64) * 60_000.0),
                session: Some(format!("arch-{i:03}")),
                tab: None,
            })
            .collect()
    }

    fn setup_sessions(
        current: usize,
        archived: usize,
        cx: &mut TestAppContext,
    ) -> (
        crate::test_support::TempDir,
        Entity<AgentSessions>,
        Entity<PanelHost>,
        &mut gpui::VisualTestContext,
    ) {
        let dir = crate::test_support::TempDir::new("hl-sessions-test");
        let paths = dir.app_paths();
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| EmptyRoot);
        let (entity, host) = cx.update(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let s = cx.new(|cx| {
                let mut s = AgentSessions::new(connection, io, WeakEntity::new_invalid(), cx);
                s.test_current = Some(make_current(current));
                s.test_archived = Some(make_archived(archived));
                s.ensure_filter(window, cx);
                s
            });
            let host = cx.new(|_| PanelHost(s.clone()));
            (s, host)
        });
        (dir, entity, host, cx)
    }

    #[gpui::test]
    fn active_and_archived_sessions_virtualize_500_rows(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(500, 500, cx);
        cx.simulate_resize(size(px(500.), px(700.)));

        // Active sessions (ListState)
        cx.update(|_, cx| Tracker::clear(cx));
        entity.update(cx, |s, _| s.built_current.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(500.), px(700.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let built_cur = entity.read_with(cx, |s, _| s.built_current.get());
        assert!(
            built_cur > 0 && built_cur < 60,
            "expected only visible + overdraw rows for 500 active sessions, got {built_cur}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "sessions:sess-000").is_some());
            assert!(Tracker::find(cx, "sessions:sess-499").is_none());
        });

        // Archived sessions (uniform_list)
        entity.update(cx, |s, _| {
            s.view = View::Archived;
            s.built_archived.set(0);
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), size(px(500.), px(700.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let built_arch = entity.read_with(cx, |s, _| s.built_archived.get());
        assert!(
            built_arch > 0 && built_arch < 30,
            "expected only visible rows for 500 archived sessions, got {built_arch}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "archived:arch-000").is_some());
            assert!(Tracker::find(cx, "archived:arch-499").is_none());
        });
    }

    #[gpui::test]
    fn tall_viewport_first_frame_fills_max_h(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(200, 0, cx);
        let viewport = size(px(500.), px(1500.));
        cx.simulate_resize(viewport);
        let expected_max_h = cx.update(|window, _| {
            window.viewport_size().height - zpx(CHROME).to_pixels(window.rem_size())
        });

        entity.update(cx, |s, _| s.built_current.set(0));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let frame1_h = entity.read_with(cx, |s, _| s.current_list_height.get());
        let built = entity.read_with(cx, |s, _| s.built_current.get());
        assert!(
            (frame1_h - expected_max_h).abs() <= px(0.5),
            "first frame height {frame1_h:?} should equal max_h {expected_max_h:?}"
        );
        assert!(
            built > 0 && built < 60,
            "expected virtualized row count at 1500px viewport, got {built}"
        );

        // Second frame stays at the same height (no jump).
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let frame2_h = entity.read_with(cx, |s, _| s.current_list_height.get());
        assert!(
            (frame2_h - expected_max_h).abs() <= px(0.5),
            "second frame height {frame2_h:?} should remain {expected_max_h:?}"
        );
    }

    #[gpui::test]
    fn reopening_popover_resets_scroll_to_top(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(200, 200, cx);
        let viewport = size(px(500.), px(700.));
        cx.simulate_resize(viewport);

        // Open, render, and scroll active sessions down to row 100.
        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_open(true, View::Current, window, cx));
        });
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        entity.update(cx, |s, _| {
            s.current_list.scroll_to(ListOffset {
                item_ix: 100,
                offset_in_item: px(0.),
            });
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "sessions:sess-100").is_some());
            assert!(Tracker::find(cx, "sessions:sess-000").is_none());
        });

        // Also scroll archived sessions down to row 150.
        entity.update(cx, |s, _| {
            s.view = View::Archived;
            s.archived_scroll
                .scroll_to_item(150, gpui::ScrollStrategy::Top);
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "archived:arch-150").is_some());
            assert!(Tracker::find(cx, "archived:arch-000").is_none());
        });

        // Closing and reopening resets both lists to the top.
        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_open(false, View::Current, window, cx));
            entity.update(cx, |s, cx| s.set_open(true, View::Current, window, cx));
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        assert_eq!(
            entity.read_with(cx, |s, _| s.current_list.logical_scroll_top().item_ix),
            0
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "sessions:sess-000").is_some());
            assert!(Tracker::find(cx, "sessions:sess-100").is_none());
        });

        entity.update(cx, |s, _| s.view = View::Archived);
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().flex().child(host.clone())
        });
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "archived:arch-000").is_some());
            assert!(Tracker::find(cx, "archived:arch-150").is_none());
        });
    }

    #[gpui::test]
    fn panel_render_never_resets_placeholder_or_creates_filter(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(5, 5, cx);
        let viewport = size(px(500.), px(700.));
        cx.simulate_resize(viewport);

        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_open(true, View::Current, window, cx));
        });
        let initial_filter =
            entity.read_with(cx, |s, _| s.filter.clone().expect("filter made on open"));
        let updates_after_open = entity.read_with(cx, |s, _| s.placeholder_updates);
        assert_eq!(updates_after_open, 1);

        // Repeated renders in the same view must not call `set_placeholder` or recreate `filter`.
        for _ in 0..5 {
            cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
                div().size_full().flex().child(host.clone())
            });
        }
        assert_eq!(
            entity.read_with(cx, |s, _| s.placeholder_updates),
            1,
            "rendering the sessions panel must not update placeholder on every frame"
        );
        assert_eq!(
            entity.read_with(cx, |s, _| s.filter.clone()),
            Some(initial_filter.clone()),
        );

        // Switching views updates the placeholder once, then repeated renders leave it untouched.
        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_view(View::Archived, window, cx));
        });
        assert_eq!(entity.read_with(cx, |s, _| s.placeholder_updates), 2);
        for _ in 0..5 {
            cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
                div().size_full().flex().child(host.clone())
            });
        }
        assert_eq!(entity.read_with(cx, |s, _| s.placeholder_updates), 2);
        assert_eq!(entity.read_with(cx, |s, _| s.follow_calls), 0);
    }

    #[gpui::test]
    fn closing_from_archived_and_reopening_restores_current_placeholder(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(5, 5, cx);
        let viewport = size(px(500.), px(700.));
        cx.simulate_resize(viewport);

        // Open on Current -> switch to Archived -> close with View::Current (as Popover dismiss does)
        // -> reopen on Current: placeholder must revert to Current, not stay stale on Archived.
        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_open(true, View::Current, window, cx));
            entity.update(cx, |s, cx| s.set_view(View::Archived, window, cx));
        });
        assert_eq!(
            entity.read_with(cx, |s, _| s.last_placeholder),
            Some(AgentSessions::placeholder_for(View::Archived))
        );

        cx.update(|window, cx| {
            entity.update(cx, |s, cx| s.set_open(false, View::Current, window, cx));
            entity.update(cx, |s, cx| s.set_open(true, View::Current, window, cx));
        });
        assert_eq!(
            entity.read_with(cx, |s, _| s.last_placeholder),
            Some(AgentSessions::placeholder_for(View::Current)),
            "B6: reopening after dismissing from Archived must restore Current placeholder"
        );

        let updates_after_reopen = entity.read_with(cx, |s, _| s.placeholder_updates);
        for _ in 0..3 {
            cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
                div().size_full().flex().child(host.clone())
            });
        }
        assert_eq!(
            entity.read_with(cx, |s, _| s.placeholder_updates),
            updates_after_reopen
        );
    }

    /// Anchored, the panel gets the window as its room; it still ends at its last row.
    #[gpui::test]
    fn archived_view_ends_at_its_list_when_anchored(cx: &mut TestAppContext) {
        let (_dir, entity, host, cx) = setup_sessions(0, 500, cx);
        let viewport = size(px(500.), px(900.));
        cx.simulate_resize(viewport);
        entity.update(cx, |s, _| s.view = View::Archived);
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), viewport, |_, _| {
            div().size_full().child(
                gpui::anchored()
                    .position(point(px(10.), px(100.)))
                    .child(host.clone()),
            )
        });
        cx.update(|_, cx| {
            let panel = Tracker::find(cx, "sessions-popover").expect("panel");
            let last = (0..500)
                .filter_map(|i| Tracker::find(cx, &format!("archived:arch-{i:03}")))
                .map(|row| row.bottom())
                .fold(px(0.), Pixels::max);
            assert!(
                panel.bottom() - last < px(42.),
                "the panel ends within a row of its list: {panel:?}, last row ends at {last:?}"
            );
        });
    }
}
