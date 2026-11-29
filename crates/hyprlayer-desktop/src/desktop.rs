//! The root view: plain lists of projects, workstreams and sessions, the recovery screen while
//! there is no server, and the state dump the drive bridge and the E2E tier read.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window,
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
use crate::features::terminal::{Kind, Terminals};
use crate::io::Io;
use crate::omarchy;
use crate::query::{fetch, Fetch, Query};
use crate::recovery::Recovery;
use crate::terminal_theme;

pub struct Desktop {
    pub connection: Entity<Connection>,
    pub projects: Entity<Query<(), Vec<ProjectView>>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub terminals: Entity<Terminals>,
    /// The workstream new terminal tabs open in.
    selected: Option<String>,
    appearance: Mode,
    /// Wins over `appearance` while set, as the Tauri app's default `system` mode lets it.
    omarchy: Option<OmarchyTheme>,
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
        let terminals = cx.new(|_| Terminals::new(connection.clone(), io.clone()));
        let subscriptions = vec![
            cx.observe(&terminals, |_, _, cx| cx.notify()),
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
            terminals,
            selected: None,
            appearance,
            omarchy,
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
            "selectedWorkstream": self.selected,
            "terminals": self.terminals.read(cx).dump(cx),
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
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let heading = match &rows {
            Some(rows) => format!("{} · {}", title.to_uppercase(), rows.len()),
            None => format!("{} · …", title.to_uppercase()),
        };
        let selectable = id == "workstreams";
        let list: Vec<_> = rows
            .unwrap_or_default()
            .into_iter()
            .map(|(item, label)| {
                let key = format!("{id}:{item}");
                let selected = selectable && self.selected.as_deref() == Some(item.as_str());
                let el = row(SharedString::from(key.clone()), Tier::Standard, cx)
                    .typed(Type::Ui)
                    .when(selected, |el| el.bg(t.accent.opacity(0.15)))
                    .when(selectable, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(item.clone());
                            cx.notify();
                        }))
                    })
                    .child(label);
                tracked(key, el)
            })
            .collect();
        tracked(
            id,
            div()
                .id(id)
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .border_b_1()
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

impl Desktop {
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn open_terminal(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        self.terminals
            .update(cx, |terminals, cx| terminals.open(kind, window, cx));
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let workstream = self.selected.clone();
        let button =
            |id: &'static str, label: &'static str, kind: Option<Kind>, cx: &mut Context<Self>| {
                let enabled = kind.is_some();
                tracked(
                    id,
                    div()
                        .id(id)
                        .relative()
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .typed(Type::Ui)
                        .text_color(if enabled { t.ink } else { t.ink_4 })
                        .when_some(kind, |el, kind| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_terminal(kind.clone(), window, cx)
                                }))
                        })
                        .child(label),
                )
            };
        let shell = workstream
            .clone()
            .map(|workstream| Kind::Shell { workstream });
        let agent = workstream.clone().map(|workstream| Kind::Agent {
            workstream,
            engine: hyprlayer_core::settings::DEFAULT_ENGINE_ID.into(),
        });
        let script = workstream.map(|workstream| Kind::Script {
            workstream,
            kind: hyprlayer_models::ScriptKind::Run,
        });
        div()
            .h(px(40.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(button("terminal-new-shell", "New shell", shell, cx))
            .child(button("terminal-new-agent", "Claude", agent, cx))
            .child(button("terminal-new-script", "Run script", script, cx))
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
        let body = match Recovery::for_status(&status, &target) {
            Some(recovery) => {
                let connection = self.connection.clone();
                let retry = move |_: &mut Window, cx: &mut App| {
                    connection.update(cx, |c, cx| c.connect(cx))
                };
                recovery.render(attempting, retry, cx).into_any_element()
            }
            None => {
                let (projects, workstreams, sessions) = (
                    self.project_rows(cx),
                    self.workstream_rows(cx),
                    self.session_rows(cx),
                );
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .w(px(300.0))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(t.edge)
                            .child(self.section("projects", "Projects", projects, cx))
                            .child(self.section("workstreams", "Workstreams", workstreams, cx))
                            .child(self.section("sessions", "Sessions", sessions, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(self.toolbar(cx))
                            .child(div().flex_1().min_h_0().child(self.terminals.clone())),
                    )
                    .into_any_element()
            }
        };
        let label = match status {
            Status::Connected { .. } => format!("Connected to {target}"),
            Status::Connecting => format!("Connecting to {target}"),
            Status::Lost { .. } | Status::Blocked { .. } => format!("Not connected to {target}"),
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
            .child(tracked(
                "status",
                div()
                    .relative()
                    .h(px(22.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(t.edge)
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(label),
            ))
    }
}
