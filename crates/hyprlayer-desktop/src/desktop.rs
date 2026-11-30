//! The root view: the navigation shell, the recovery screen while the first connect fails, and
//! the state dump the drive bridge and the E2E tier read. G7's session list and open session sit
//! beside the shell until the session view moves onto the `tabs::kinds` seam.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, relative, App, AppContext as _, ClickEvent, Context, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
};
use gpui_component::TitleBar;
use hyprlayer_core::omarchy::{OmarchyStatus, OmarchyTheme};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::TerminalTheme;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::theme::{self, tokens, Mode, Tokens};
use hyprlayer_ui::track::{tracked, Tracker};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::config::Config;
use crate::connection::{Connection, Status};
use crate::events::Topic;
use crate::features::session::drafts::Drafts;
use crate::features::session::model::{SessionModel, SessionNotice, Watch};
use crate::features::session::store::Unsent;
use crate::features::session::view::SessionView;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::notify;
use crate::omarchy;
use crate::query::{fetch, Fetch, Query};
use crate::recovery::Recovery;
use crate::terminal_theme;

pub struct Desktop {
    pub connection: Entity<Connection>,
    pub projects: Entity<Query<(), Vec<ProjectView>>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    /// The session a row opened; one at a time until the navigation shell (G9).
    pub session: Option<Entity<SessionModel>>,
    pub view: Option<Entity<SessionView>>,
    pub watch: Entity<Watch>,
    drafts: Entity<Drafts>,
    /// Each closed session's sends, which outlive its model.
    kept: HashMap<String, Unsent>,
    io: Io,
    pub navigation: Entity<Navigation>,
    appearance: Mode,
    /// Wins over `appearance` while set, as the Tauri app's default `system` mode lets it.
    omarchy: Option<OmarchyTheme>,
    _subscriptions: Vec<Subscription>,
    _session: Vec<Subscription>,
    _omarchy_watch: Option<Task<()>>,
}

fn look(appearance: Mode, omarchy: Option<&OmarchyTheme>) -> (Mode, Tokens, TerminalTheme) {
    match omarchy {
        Some(t) => (omarchy::mode(t), omarchy::tokens(t), omarchy::terminal(t)),
        None => (
            appearance,
            Tokens::for_mode(appearance),
            terminal_theme::for_mode(appearance),
        ),
    }
}

fn hex(c: Hsla) -> String {
    let c = c.to_rgb();
    let byte = |v: f32| (v * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

/// One list's rows as (tracker key, label).
type Rows = Vec<(String, String)>;

fn list<T: Send + 'static>(
    topics: &'static [Topic],
    read: Fetch<(), T>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<Desktop>,
) -> Entity<Query<(), T>> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Query::new((), topics, read, connection, io, cx))
}

impl Desktop {
    pub fn new(config: Config, io: Io, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance = Mode::from_appearance(window.appearance());
        let omarchy_dir = config.omarchy.clone();
        let omarchy = omarchy_dir
            .as_deref()
            .and_then(|dir| omarchy::read(dir).theme);
        let (mode, t, terminal) = look(appearance, omarchy.as_ref());
        theme::install(mode, t, cx);
        let drafts = cx.new(|_| Drafts::load(&config.paths.config, io.clone()));
        let config_dir = config.paths.config.clone();
        let connection = cx.new(|cx| Connection::new(config, io.clone(), terminal, cx));
        let projects = list(
            &[Topic::Bootstrap],
            fetch(|c, ()| async move { c.get_bootstrap().await.map(|b| b.projects) }),
            &connection,
            &io,
            cx,
        );
        let workstreams = list(
            &[Topic::Workstreams],
            fetch(|c, ()| async move { c.list_all_workstreams().await }),
            &connection,
            &io,
            cx,
        );
        let sessions = list(
            &[Topic::ActiveSessions],
            fetch(|c, ()| async move { c.list_active_sessions().await }),
            &connection,
            &io,
            cx,
        );
        let watch = cx.new(|cx| Watch::new(connection.clone(), io.clone(), cx));
        let navigation = cx.new(|cx| {
            let (c, p, w, s) = (
                connection.clone(),
                projects.clone(),
                workstreams.clone(),
                sessions.clone(),
            );
            Navigation::new(c, io.clone(), p, w, s, &config_dir, cx)
        });
        let subscriptions = vec![
            cx.observe(&connection, |_, _, cx| cx.notify()),
            cx.observe(&projects, |_, _, cx| cx.notify()),
            cx.observe(&workstreams, |_, _, cx| cx.notify()),
            cx.observe(&sessions, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                let appearance = Mode::from_appearance(window.appearance());
                if appearance != this.appearance {
                    this.appearance = appearance;
                    this.restyle(cx);
                }
            }),
            // The user coming back is the strongest signal a retry is worth making (`reconnect.ts`).
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                this.connection.update(cx, |c, cx| {
                    c.set_foreground(active);
                    if active {
                        c.connect(cx);
                    }
                });
                if let Some(session) = this.session.clone().filter(|_| active) {
                    session.update(cx, |m, cx| m.check_auth(cx));
                }
            }),
        ];
        let omarchy_watch = omarchy_dir.map(|dir| {
            let mut statuses = omarchy::watch(dir, &io);
            cx.spawn(async move |this, cx| {
                while let Some(status) = statuses.recv().await {
                    if this.update(cx, |this, cx| this.follow(status, cx)).is_err() {
                        return;
                    }
                }
            })
        });
        connection.update(cx, |c, cx| c.connect(cx));
        Self {
            connection,
            projects,
            workstreams,
            sessions,
            session: None,
            view: None,
            watch,
            drafts,
            kept: HashMap::new(),
            io,
            navigation,
            appearance,
            omarchy,
            _subscriptions: subscriptions,
            _session: Vec::new(),
            _omarchy_watch: omarchy_watch,
        }
    }

    fn restyle(&mut self, cx: &mut Context<Self>) {
        let (mode, t, terminal) = look(self.appearance, self.omarchy.as_ref());
        theme::install(mode, t, cx);
        self.connection
            .update(cx, |c, cx| c.set_terminal(terminal, cx));
        cx.notify();
    }

    /// `refreshOmarchyTheme` for a user who never picked a theme, the only mode this client has.
    fn follow(&mut self, status: OmarchyStatus, cx: &mut Context<Self>) {
        self.omarchy = match (status.installed, status.theme) {
            (false, _) => None,
            // A palette that fails to parse, often mid-write, keeps the last one.
            (true, None) => return,
            (true, Some(theme)) => Some(theme),
        };
        self.restyle(cx);
    }

    /// Opens the session a `sessions:<id>` row names, in place of the one open.
    pub fn open_session(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A model whose open failed is replaced, so a click retries it.
        let open = self.session.as_ref().map(|s| s.read(cx));
        if open.is_some_and(|m| m.id() == id && (m.entry().is_some() || m.error().is_none())) {
            return;
        }
        let Some(row) = self
            .sessions
            .read(cx)
            .current(cx)
            .and_then(|rows| rows.iter().find(|a| a.session.id == id))
            .cloned()
        else {
            return;
        };
        self.keep(cx);
        let unsent = self.kept.remove(id).unwrap_or_default();
        let (connection, io, watch) =
            (self.connection.clone(), self.io.clone(), self.watch.clone());
        let model = cx
            .new(|cx| SessionModel::open(&row, unsent, connection.clone(), io.clone(), watch, cx));
        self.watch.update(cx, |w, _| w.track(&model));
        let drafts = self.drafts.clone();
        let view =
            cx.new(|cx| SessionView::new(&row, model.clone(), connection, io, drafts, window, cx));
        self._session = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model, window, move |this, _, notice, window, cx| {
                if *notice == SessionNotice::NeedsYou {
                    this.needs_you(&row, window, cx);
                }
            }),
        ];
        self.session = Some(model);
        self.view = Some(view);
        cx.notify();
    }

    pub fn close_session(&mut self, cx: &mut Context<Self>) {
        self.keep(cx);
        self.view = None;
        self._session.clear();
        // The server stops counting this client a viewer of it.
        self.watch.update(cx, |w, _| w.schedule());
        cx.notify();
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = self.session.take() {
            let (id, unsent) = model.update(cx, |m, _| (m.id().to_string(), m.take_unsent()));
            self.kept.insert(id, unsent);
        }
    }

    /// `maybeNotifyTransition`: only for a session out of view.
    fn needs_you(&self, row: &ActiveSession, window: &Window, cx: &App) {
        if window.is_window_active() {
            return;
        }
        let identifier = self.connection.read(cx).identifier().to_string();
        let title = row.workstream.title.clone();
        let body = format!("{} needs you", row.session.stage.as_str());
        self.io.handle().spawn_blocking(move || {
            if let Err(e) = notify::send(&identifier, &title, &body) {
                log::warn!("could not post a notification: {e}");
            }
        });
    }

    fn project_rows(&self, cx: &App) -> Option<Rows> {
        let projects = self.projects.read(cx).current(cx)?;
        Some(
            projects
                .iter()
                .map(|p| (p.path.clone(), p.mapped_name.clone()))
                .collect(),
        )
    }

    fn workstream_rows(&self, cx: &App) -> Option<Rows> {
        let workstreams = self.workstreams.read(cx).current(cx)?;
        Some(
            workstreams
                .iter()
                .map(|w| (w.item.id.clone(), w.item.title.clone()))
                .collect(),
        )
    }

    fn active_rows(&self, cx: &App) -> Option<Rows> {
        let sessions = self.sessions.read(cx).current(cx)?;
        Some(
            sessions
                .iter()
                .map(|a| {
                    let label = format!("{} · {}", a.workstream.title, a.session.stage.as_str());
                    (a.session.id.clone(), label)
                })
                .collect(),
        )
    }

    /// What the drive bridge's `state` op returns. A list is `null` unless it was read on the
    /// live connection, so a lost link never reports stale rows as current.
    pub fn dump(&self, cx: &App) -> Value {
        let conn = self.connection.read(cx);
        let connection = match conn.status() {
            Status::Connecting => json!({ "state": "connecting" }),
            Status::Connected { outdated } => json!({ "state": "connected", "outdated": outdated }),
            Status::Lost { error } => json!({
                "state": "lost",
                "code": error.as_ref().map(|e| &e.code),
                "message": error.as_ref().map(|e| &e.message),
            }),
            Status::Blocked { title, error } => {
                json!({ "state": "blocked", "title": title, "code": error.code, "message": error.message })
            }
        };
        let rows = |rows: Option<Rows>| {
            rows.map(|rows| {
                rows.into_iter()
                    .map(|(key, label)| json!({ "key": key, "label": label }))
                    .collect::<Vec<_>>()
            })
        };
        let painted: Vec<SharedString> = Tracker::ids(cx).into_iter().map(|(id, _)| id).collect();
        json!({
            "target": conn.target().name(),
            "connection": connection,
            "attempting": conn.attempting(),
            "connects": conn.connects(),
            "gaps": conn.gaps(),
            "transcriptSync": conn.transcript_sync(),
            "lists": {
                "projects": rows(self.project_rows(cx)),
                "workstreams": rows(self.workstream_rows(cx)),
                "sessions": rows(self.active_rows(cx)),
            },
            "fetches": {
                "projects": self.projects.read(cx).fetches(),
                "workstreams": self.workstreams.read(cx).fetches(),
                "sessions": self.sessions.read(cx).fetches(),
            },
            "session": match (&self.view, &self.session) {
                (Some(view), _) => Some(view.read(cx).dump(cx)),
                (None, Some(model)) => Some(model.read(cx).dump()),
                (None, None) => None,
            },
            "watches": self.watch.read(cx).sends(),
            "painted": painted,
            "shell": self.navigation.read(cx).dump(cx),
            "theme": {
                "mode": if gpui_component::Theme::global(cx).is_dark() { "dark" } else { "light" },
                "omarchy": self.omarchy.as_ref().map(|t| &t.name),
                "surface": hex(tokens(cx).surface),
                "titleBar": hex(gpui_component::Theme::global(cx).colors.title_bar),
            },
        })
    }

    fn section(
        &self,
        id: &'static str,
        title: &str,
        rows: Option<Rows>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let heading = match &rows {
            Some(rows) => format!("{} · {}", title.to_uppercase(), rows.len()),
            None => format!("{} · …", title.to_uppercase()),
        };
        let list = rows.unwrap_or_default().into_iter().map(|(key, label)| {
            let tracker = format!("{id}:{key}");
            let mut el = row(SharedString::from(tracker.clone()), Tier::Standard, cx)
                .typed(Type::Ui)
                .child(label);
            if id == "sessions" {
                el = el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_session(&key, window, cx)
                }));
            }
            tracked(tracker, el)
        });
        tracked(
            id,
            div()
                .id(id)
                .relative()
                // Beside two 60% panes a basis-0 column shrinks to nothing.
                .flex_none()
                .w(px(220.0))
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(t.edge)
                .child(
                    div()
                        .h(px(28.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(heading),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-rows")))
                        .flex_1()
                        .overflow_y_scroll()
                        .px(px(4.0))
                        .children(list),
                ),
        )
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Tracker::clear(cx);
        let t = tokens(cx);
        let (status, target, attempting) = {
            let c = self.connection.read(cx);
            (c.status().clone(), c.target().name(), c.attempting())
        };
        // Only a launch that never connected blocks; a dropped link keeps the shell.
        let blocked = matches!(status, Status::Blocked { .. });
        let body = match Recovery::for_status(&status, &target).filter(|_| blocked) {
            Some(recovery) => {
                let connection = self.connection.clone();
                let retry = move |_: &mut Window, cx: &mut App| {
                    connection.update(cx, |c, cx| c.connect(cx))
                };
                recovery.render(attempting, retry, cx).into_any_element()
            }
            None => div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .flex_grow(3.)
                        .flex_basis(relative(0.6))
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .child(self.navigation.clone()),
                )
                .child(self.section("sessions", "Sessions", self.active_rows(cx), cx))
                .when_some(self.view.clone(), |el, view| {
                    el.child(
                        div()
                            .flex_grow(3.)
                            .flex_basis(relative(0.6))
                            .min_w_0()
                            .min_h_0()
                            .child(view),
                    )
                })
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .text_color(t.ink)
            .typed(Type::Body)
            .child(
                TitleBar::new().on_close_window(|_, _, cx| cx.quit()).child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Hyprlayer"),
                ),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
