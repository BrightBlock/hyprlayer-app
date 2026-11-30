//! The root view: the navigation shell, the recovery screen while the first connect fails, and
//! the state dump the drive bridge and the E2E tier read.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
};
use gpui_component::TitleBar;
use hyprlayer_core::omarchy::{OmarchyStatus, OmarchyTheme};
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary, ProjectView};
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
use crate::features::onboarding::{self, Onboarding};
use crate::features::terminal;
use crate::features::tour::Tour;
use crate::io::Io;
use crate::keymap::{Dismiss, HelpResumeTour, HelpTour, HelpWhatsNew};
use crate::navigation::{NavEvent, Navigation};
use crate::omarchy;
use crate::query::{fetch, Fetch, Query};
use crate::recovery::Recovery;
use crate::services::Services;
use crate::terminal_theme;

/// Setup is state, not derived: it opens on a missing CLI config and stays up until closed.
pub enum Setup {
    Hidden,
    Shown(Entity<Onboarding>, Subscription),
}

pub struct Desktop {
    pub connection: Entity<Connection>,
    pub projects: Entity<Query<(), Vec<ProjectView>>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub navigation: Entity<Navigation>,
    /// The whole bootstrap: the CLI config's state, the binaries, the projects.
    pub bootstrap: Entity<Query<(), BootstrapResult>>,
    pub tour: Entity<Tour>,
    pub setup: Setup,
    /// Closed once this launch, it doesn't open on its own again (`onboardingState.ts`).
    setup_dismissed: bool,
    setup_gate: bool,
    services: Services,
    appearance: Mode,
    /// Wins over `appearance` while set, as the Tauri app's default `system` mode lets it.
    omarchy: Option<OmarchyTheme>,
    /// Every window draw renders the root, so an idle window's count stands still.
    renders: u64,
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
        let setup_gate = config.setup_gate;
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
        let services = crate::services::Services {
            connection: connection.clone(),
            io: io.clone(),
            workstreams: workstreams.clone(),
            sessions: sessions.clone(),
        };
        crate::features::plan::register(services.clone(), cx);
        crate::features::goals::register(services.clone(), cx);
        let navigation = cx.new(|cx| {
            let (c, p, w, s) = (
                connection.clone(),
                projects.clone(),
                workstreams.clone(),
                sessions.clone(),
            );
            Navigation::new(c, io.clone(), p, w, s, &config_dir, cx)
        });
        terminal::register(connection.clone(), io.clone(), cx);
        let bootstrap = list(
            &[Topic::Bootstrap],
            fetch(|c, ()| async move { c.get_bootstrap().await }),
            &connection,
            &io,
            cx,
        );
        let tour = cx.new(|cx| {
            let (n, c, b) = (navigation.clone(), connection.clone(), bootstrap.clone());
            Tour::new(&config_dir, &io, n, c, b, cx)
        });
        navigation.update(cx, |n, _| n.tour = Some(tour.downgrade()));
        let subscriptions = vec![
            cx.observe(&connection, |_, _, cx| cx.notify()),
            cx.observe(&projects, |_, _, cx| cx.notify()),
            cx.observe(&workstreams, |_, _, cx| cx.notify()),
            cx.observe(&sessions, |_, _, cx| cx.notify()),
            cx.observe_in(&bootstrap, window, |this, _, window, cx| {
                this.follow_bootstrap(window, cx)
            }),
            cx.subscribe_in(
                &navigation,
                window,
                |this, _, event: &NavEvent, window, cx| {
                    if matches!(event, NavEvent::OpenSetup) {
                        this.open_setup(window, cx);
                    }
                },
            ),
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
            bootstrap,
            tour,
            setup: Setup::Hidden,
            setup_dismissed: false,
            setup_gate,
            services,
            appearance,
            omarchy,
            renders: 0,
            _subscriptions: subscriptions,
            _omarchy_watch: omarchy_watch,
        }
    }

    /// A live read of a missing CLI config opens setup, unless it was closed this launch.
    fn follow_bootstrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.bootstrap.read(cx).current(cx).map(|b| &b.config);
        let ready = matches!(config, Some(ConfigSummary::Ready { .. }));
        let missing = matches!(config, Some(ConfigSummary::Missing { .. }));
        if config.is_some() {
            self.navigation.update(cx, |n, cx| {
                if n.setup_required == ready {
                    n.setup_required = !ready;
                    cx.notify();
                }
            });
        }
        if missing
            && self.setup_gate
            && !self.setup_dismissed
            && matches!(self.setup, Setup::Hidden)
        {
            self.open_setup(window, cx);
        }
        cx.notify();
    }

    /// Always from step 1, as the webview's route mounts it fresh.
    pub fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (services, bootstrap) = (self.services.clone(), self.bootstrap.clone());
        let wizard = cx.new(|cx| Onboarding::new(services, bootstrap, window, cx));
        let closed = cx.subscribe(&wizard, |this, _, _: &onboarding::Close, cx| {
            this.close_setup(cx)
        });
        self.setup = Setup::Shown(wizard, closed);
        self.tour.update(cx, |t, cx| t.set_suspended(true, cx));
        cx.notify();
    }

    fn close_setup(&mut self, cx: &mut Context<Self>) {
        self.setup = Setup::Hidden;
        self.setup_dismissed = true;
        self.tour.update(cx, |t, cx| t.set_suspended(false, cx));
        cx.notify();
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
            "painted": painted,
            "renders": self.renders,
            "shell": self.navigation.read(cx).dump(cx),
            "tour": self.tour.read(cx).dump(cx),
            "setup": match &self.setup {
                Setup::Shown(wizard, _) => wizard.read(cx).dump(cx),
                Setup::Hidden => Value::Null,
            },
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
            None => match &self.setup {
                Setup::Shown(wizard, _) => wizard.clone().into_any_element(),
                Setup::Hidden => self.navigation.clone().into_any_element(),
            },
        };
        // Setup replaces the shell: none of its commands, and no tour, while it shows.
        let shell = !blocked && matches!(self.setup, Setup::Hidden);
        let tour = shell.then(|| self.tour.clone());
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.surface)
            // Esc pauses a running step before the shell's Dismiss sees it.
            .when(shell, |el| {
                el.capture_action(cx.listener(|this, _: &Dismiss, _, cx| {
                    if this.tour.read(cx).active_step() {
                        this.tour.update(cx, |t, cx| t.pause(cx));
                        cx.stop_propagation();
                    }
                }))
                .on_action(cx.listener(|this, _: &HelpTour, _, cx| {
                    this.tour.update(cx, |t, cx| t.take_the_tour(cx))
                }))
                .on_action(cx.listener(|this, _: &HelpWhatsNew, _, cx| {
                    this.tour.update(cx, |t, cx| t.show_whats_new(cx))
                }))
                .on_action(cx.listener(|this, _: &HelpResumeTour, _, cx| {
                    this.tour.update(cx, |t, cx| t.resume(cx))
                }))
            })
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
            .children(tour)
    }
}
