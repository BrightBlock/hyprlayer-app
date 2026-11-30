//! The root view: the navigation shell with sessions as its `session` tabs, the recovery screen
//! while the first connect fails, and the state dump the drive bridge and the E2E tier read.

use gpui::{
    div, App, AppContext as _, Context, Entity, Hsla, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window,
};
use gpui_component::TitleBar;
use hyprlayer_core::omarchy::{OmarchyStatus, OmarchyTheme};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::TerminalTheme;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::theme::{self, tokens, Mode, Tokens};
use hyprlayer_ui::track::Tracker;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::config::Config;
use crate::connection::{Connection, Status};
use crate::events::Topic;
use crate::features::session::drafts::Drafts;
use crate::features::session::model::Watch;
use crate::features::session::tab::{SessionTab, SessionTabs};
use crate::features::settings::store::Settings;
use crate::features::terminal;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::omarchy;
use crate::query::{fetch, Fetch, Query};
use crate::recovery::Recovery;
use crate::tabs::kinds;
use crate::tabs::tree::SESSION;
use crate::terminal_theme;

pub struct Desktop {
    pub connection: Entity<Connection>,
    pub projects: Entity<Query<(), Vec<ProjectView>>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub navigation: Entity<Navigation>,
    pub watch: Entity<Watch>,
    appearance: Mode,
    /// Wins over `appearance` while set, as the Tauri app's default `system` mode lets it.
    omarchy: Option<OmarchyTheme>,
    /// Every window draw renders the root, so an idle window's count stands still.
    renders: u64,
    /// The drive bridge's type specimen, shown in place of the page for parity captures.
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    pub specimen: bool,
    _subscriptions: Vec<Subscription>,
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
        let config_dir = config.paths.config.clone();
        let drafts = cx.new(|_| Drafts::load(&config_dir, io.clone()));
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
        let settings = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| Settings::new(connection, io, cx))
        };
        let services = crate::services::Services {
            connection: connection.clone(),
            io: io.clone(),
            workstreams: workstreams.clone(),
            sessions: sessions.clone(),
            settings,
        };
        crate::features::plan::register(services.clone(), cx);
        crate::features::goals::register(services.clone(), cx);
        let navigation = cx.new(|cx| {
            let (p, w, s) = (projects.clone(), workstreams.clone(), sessions.clone());
            Navigation::new(services, p, w, s, &config_dir, cx)
        });
        let watch = cx.new(|cx| Watch::new(connection.clone(), io.clone(), cx));
        let tabs = SessionTabs::new(
            connection.clone(),
            io.clone(),
            sessions.clone(),
            workstreams.clone(),
            watch.clone(),
            drafts,
            navigation.downgrade(),
        );
        kinds::register(SESSION, tabs, cx);
        terminal::register(connection.clone(), io.clone(), cx);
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
            navigation,
            watch,
            appearance,
            omarchy,
            renders: 0,
            #[cfg(any(debug_assertions, feature = "drive-bridge"))]
            specimen: false,
            _subscriptions: subscriptions,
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

    fn session_rows(&self, cx: &App) -> Option<Rows> {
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

    /// The session tab shown in the focused pane.
    pub fn session_tab(&self, cx: &App) -> Option<Entity<SessionTab>> {
        let nav = self.navigation.read(cx);
        SessionTab::of(&nav.active_view()?)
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
                "sessions": rows(self.session_rows(cx)),
            },
            "fetches": {
                "projects": self.projects.read(cx).fetches(),
                "workstreams": self.workstreams.read(cx).fetches(),
                "sessions": self.sessions.read(cx).fetches(),
            },
            "session": self.session_tab(cx).map(|tab| tab.read(cx).dump(cx)),
            "watches": self.watch.read(cx).sends(),
            "painted": painted,
            "renders": self.renders,
            "shell": self.navigation.read(cx).dump(cx),
            "theme": {
                "mode": if gpui_component::Theme::global(cx).is_dark() { "dark" } else { "light" },
                "omarchy": self.omarchy.as_ref().map(|t| &t.name),
                "surface": hex(tokens(cx).surface),
                "titleBar": hex(gpui_component::Theme::global(cx).colors.title_bar),
            },
        })
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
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
            None => self.navigation.clone().into_any_element(),
        };
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let body = if self.specimen {
            crate::drive::specimen(t)
        } else {
            body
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
