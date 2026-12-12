//! One PTY on screen: its frame stream into a `FrameScreen`, painted by the grid, with keys,
//! mouse, IME, paste and copy sent back.

mod agent;
mod input;
mod stream;

#[cfg(feature = "test-support")]
pub use input::{HOLD_USER_GESTURE, UPLOAD_DROPS};
pub(super) use stream::close_if_stopped;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use ghostty_vt::{ActiveScreen, FocusEvent};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Bounds, Context, Entity, ExternalPaths, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
};
use hyprlayer_client::terminal::FrameScreen;
use hyprlayer_models::{PtyAgentState, PtyLaunchSession, ScriptKind, TerminalTheme};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::terminal::{
    grid, select, Colors, Highlight, Metrics, PaintLog, Point, ShapeCache, SnapshotCache,
};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::{oneshot, watch};

use self::agent::watches;
use self::input::program_wins;
use self::stream::{drain, end, Link, Msg};
use super::detect::Tail;
use super::swap::Swap;
use crate::connection::{Connection, Notice};
use crate::io::Io;
use crate::tabs::kinds::TabPlace;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Shell {
        workstream: String,
    },
    /// An engine's CLI (`claude`, `codex`, …) in a PTY.
    Agent {
        workstream: String,
        engine: String,
    },
    Script {
        workstream: String,
        kind: ScriptKind,
    },
    /// A PTY someone else opened, by id.
    Attach {
        terminal: String,
    },
    /// Setup's own PTY (`SetupTerminal`): no tab, so nothing is written back.
    Setup(SetupCommand),
    /// A script's kept output, drawn once with no PTY (`ScriptOutputView`).
    Output {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupCommand {
    /// A package manager's install line, through the server's shell.
    Shell(String),
    /// The hyprlayer CLI with these arguments.
    Cli(Vec<String>),
}

impl Kind {
    pub fn label(&self) -> String {
        match self {
            Self::Shell { .. } => "Shell".into(),
            Self::Agent { engine, .. } => engine.clone(),
            Self::Script { kind, .. } => format!("Script · {}", kind.as_str()),
            Self::Attach { .. } => "Terminal".into(),
            Self::Setup(_) => "Setup".into(),
            Self::Output { .. } => "Output".into(),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Shell { .. } => "shell",
            Self::Agent { .. } => "agent",
            Self::Script { .. } => "script",
            Self::Attach { .. } => "attach",
            Self::Setup(_) => "setup",
            Self::Output { .. } => "output",
        }
    }

    /// The engine whose blocked prompts its output is read for; an attached PTY's is its listing's.
    fn engine(&self) -> &str {
        match self {
            Self::Agent { engine, .. } => engine,
            _ => "",
        }
    }

    /// The PTY agent an attached tab shows.
    pub(in crate::features::terminal) fn attached(&self) -> Option<&str> {
        match self {
            Self::Attach { terminal } => Some(terminal),
            _ => None,
        }
    }

    /// What any terminal does with a file dropped on it: a shell's or agent's PTY pastes its path.
    fn takes_drops(&self) -> bool {
        matches!(
            self,
            Self::Shell { .. } | Self::Agent { .. } | Self::Attach { .. }
        )
    }

    /// A shell or agent PTY is the tab's own, so closing the tab ends it.
    pub(in crate::features::terminal) fn owns_pty(&self) -> bool {
        matches!(
            self,
            Self::Shell { .. } | Self::Agent { .. } | Self::Setup(_)
        )
    }
}

/// What a view's owner hears: the PTY it opened, and how its program ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Opened(String),
    Exited,
    Failed,
}

impl gpui::EventEmitter<Lifecycle> for TerminalView {}

/// An unhooked agent's detected state changed, so its tab's dot repaints.
pub struct Detected;

impl gpui::EventEmitter<Detected> for TerminalView {}

/// An agent tab's launch, for the status bar's relaunch and bypass toggle.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentLaunch {
    pub engine: String,
    pub terminal: Option<String>,
    pub session: Option<String>,
    pub bypass: bool,
}

pub struct TerminalView {
    kind: Kind,
    /// An agent's launch options; a relaunch replaces them.
    launch: PtyLaunchSession,
    /// Whether an app action's launch took, for whoever started it; dropped unsent, it didn't.
    launched: Option<oneshot::Sender<bool>>,
    /// The provider session its launch reported, which a relaunch resumes.
    session: Option<String>,
    /// The tab it fills, which learns the PTY's id; `None` in the scripts dock.
    place: Option<TabPlace>,
    connection: Entity<Connection>,
    io: Io,
    terminal: Option<String>,
    screen: FrameScreen,
    snapshot: SnapshotCache,
    shapes: ShapeCache,
    link: Link,
    tx: UnboundedSender<Msg>,
    closed: watch::Sender<bool>,
    owner: Option<bool>,
    exited: Option<Option<i32>>,
    /// A server swap holds this PTY's exit until it knows whether the agent came back.
    swapping: bool,
    error: Option<String>,
    started: bool,
    focus: FocusHandle,
    metrics: Option<Metrics>,
    /// The font size `metrics` was measured at.
    font: f32,
    family: &'static str,
    /// The grid that fits the pane, which the PTY takes while this view owns its size.
    fit: Option<(u16, u16)>,
    bounds: Option<Bounds<Pixels>>,
    selection: Option<select::Selection>,
    dragging: bool,
    pressed_at: Option<Point>,
    hover_cell: Option<(u16, u16)>,
    link_hover: Option<Highlight>,
    /// Mouse buttons held while the program tracks the mouse.
    reporting: Option<MouseButton>,
    preedit: Option<String>,
    last_gesture: Option<Instant>,
    painted: PaintLog,
    frames: u64,
    acked: u64,
    attaches: u64,
    resumes: u64,
    copies: std::collections::VecDeque<String>,
    /// An agent's output tail while no hooks report its state.
    tail: Option<Tail>,
    quiet: Option<Task<()>>,
    /// A hooked agent's last reported state, for its blocked edge.
    reported: Option<PtyAgentState>,
    _drain: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn hsla(c: hyprlayer_models::Rgb) -> gpui::Hsla {
    gpui::rgb((u32::from(c.0) << 16) | (u32::from(c.1) << 8) | u32::from(c.2)).into()
}

fn colors(theme: &TerminalTheme) -> Colors {
    let mut selection = hsla(theme.foreground);
    selection.a = 0.28;
    Colors {
        foreground: hsla(theme.foreground),
        background: hsla(theme.background),
        cursor: hsla(theme.cursor),
        ansi: theme.ansi.map(hsla),
        selection,
    }
}

impl TerminalView {
    pub fn new(
        kind: Kind,
        terminal: Option<String>,
        place: Option<TabPlace>,
        connection: Entity<Connection>,
        io: Io,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = unbounded_channel();
        let drain = cx.spawn(async move |this, cx| drain(this, rx, cx).await);
        let focus = cx.focus_handle();
        let terminal = match &kind {
            Kind::Attach { terminal } => Some(terminal.clone()),
            _ => terminal,
        };
        let view = cx.entity().downgrade();
        let subscriptions = vec![
            cx.subscribe(&connection, |this, _, notice, cx| match notice {
                Notice::Connected => {
                    this.reattach(cx);
                    this.reconcile_agent(cx);
                }
                Notice::Runtime(event) => this.follow_agent(event, cx),
                Notice::EventsMissed => this.reconcile_agent(cx),
                Notice::Lost => {}
            }),
            cx.observe(&connection, |_, _, cx| cx.notify()),
            cx.observe_global::<Swap>(Self::follow_swap),
            cx.on_focus_in(&focus, window, |this, _, cx| {
                this.claim(cx);
                this.report_focus(FocusEvent::Gained);
            }),
            cx.on_blur(&focus, window, |this, _, _| {
                this.report_focus(FocusEvent::Lost)
            }),
            cx.intercept_keystrokes(move |event, window, cx| {
                let Some(view) = view.upgrade() else { return };
                if view.read(cx).focus.is_focused(window)
                    && program_wins(&event.keystroke, &event.context_stack, cx)
                    && view.update(cx, |v, cx| v.key(&event.keystroke, false, cx))
                {
                    cx.stop_propagation();
                }
            }),
        ];
        let tail = watches(&kind).then(Tail::default);
        Self {
            kind,
            launch: PtyLaunchSession::default(),
            launched: None,
            session: None,
            place,
            connection,
            io,
            terminal,
            screen: FrameScreen::new(80, 24).expect("a frame screen"),
            snapshot: SnapshotCache::new(),
            shapes: ShapeCache::new(),
            link: Link::default(),
            tx,
            closed: watch::Sender::new(false),
            owner: None,
            exited: None,
            swapping: false,
            error: None,
            started: false,
            focus,
            metrics: None,
            font: 0.0,
            family: "",
            fit: None,
            bounds: None,
            selection: None,
            dragging: false,
            pressed_at: None,
            hover_cell: None,
            link_hover: None,
            reporting: None,
            preedit: None,
            last_gesture: None,
            painted: PaintLog::default(),
            frames: 0,
            acked: 0,
            attaches: 0,
            resumes: 0,
            copies: std::collections::VecDeque::new(),
            tail,
            quiet: None,
            reported: None,
            _drain: drain,
            _subscriptions: subscriptions,
        }
    }

    /// An app action's launch, carrying its first prompt.
    pub(in crate::features::terminal) fn with_launch(
        mut self,
        launch: PtyLaunchSession,
        launched: oneshot::Sender<bool>,
    ) -> Self {
        self.launch = launch;
        self.launched = Some(launched);
        self
    }

    /// Ends this view's stream, and its PTY if the tab owns it; an open still in flight ends what it opens.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.link.generation += 1;
        self.closed.send_replace(true);
        let (Some(client), terminal, stream) = (
            self.client(cx),
            self.terminal.clone(),
            self.link.stream.take(),
        ) else {
            return;
        };
        let (owned, attached) = (
            self.kind.owns_pty(),
            self.kind.attached().map(str::to_string),
        );
        self.io.handle().spawn(async move {
            end(&client, stream, terminal.filter(|_| owned)).await;
            if let Some(terminal) = attached {
                close_if_stopped(&client, terminal).await;
            }
        });
    }

    fn client(&self, cx: &App) -> Option<Arc<RpcClient>> {
        self.connection.read(cx).client()
    }

    pub fn agent(&self) -> Option<AgentLaunch> {
        match &self.kind {
            Kind::Agent { engine, .. } => Some(AgentLaunch {
                engine: engine.clone(),
                terminal: self.terminal.clone(),
                session: self.session.clone(),
                bypass: self.launch.bypass,
            }),
            _ => None,
        }
    }

    /// The PTY it shows, once opened.
    pub fn terminal_id(&self) -> Option<&str> {
        self.terminal.as_deref()
    }

    /// The PTY's exit, once it ended: its code, if it reported one.
    pub fn exited(&self) -> Option<Option<i32>> {
        self.exited
    }

    /// What the drive bridge and the E2E tier read: the painted grid beside the model it paints.
    pub fn dump(&self) -> Value {
        let t = self.screen.terminal();
        let screen: Vec<String> = self
            .screen
            .rows()
            .unwrap_or_default()
            .into_iter()
            .map(|(cells, _)| {
                let line: String = (cells.iter())
                    .filter(|cell| cell.wide != ghostty_vt::CellWide::SpacerTail)
                    .map(|cell| {
                        if cell.text.is_empty() || cell.style.invisible {
                            " "
                        } else {
                            &cell.text
                        }
                    })
                    .collect();
                line.trim_end().to_string()
            })
            .collect();
        let (cols, rows) = self.screen.size().unwrap_or((0, 0));
        json!({
            "kind": self.kind.name(),
            "label": self.kind.label(),
            "terminalId": self.terminal,
            "size": [cols, rows],
            "fit": self.fit.map(|(c, r)| [c, r]),
            "fontSize": self.font,
            "cell": self.metrics.as_ref().map(|m| [f32::from(m.cell.width), f32::from(m.cell.height)]),
            "owner": self.owner,
            "exited": self.exited.map(|code| json!({ "code": code })),
            "error": self.error,
            "frames": self.frames,
            "acked": self.acked,
            "attaches": self.attaches,
            "resumes": self.resumes,
            "history": self.screen.history_len().unwrap_or(0),
            "historyCount": self.link.history,
            "viewportTop": hyprlayer_ui::terminal::viewport_top(t),
            "kittyFlags": t.kitty_keyboard_flags().unwrap_or(0),
            "modifyOtherKeys": t.modify_other_keys_enabled().unwrap_or(false),
            "mouseTracking": t.mouse_tracking_enabled().unwrap_or(false),
            "alternate": t.active_screen().ok() == Some(ActiveScreen::Alternate),
            "selection": self.selection.map(|s| s.text(t)),
            "preedit": self.preedit,
            "copies": self.copies,
            "painted": *self.painted.borrow(),
            "screen": screen,
        })
    }

    pub(super) fn invalidate_hover(&mut self) {
        self.hover_cell = None;
        self.link_hover = None;
    }

    /// `Clear output`: a full reset of the screen and its history, as xterm's `reset()`.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.invalidate_hover();
        self.screen.write(b"\x1bc");
        self.selection = None;
        cx.notify();
    }

    /// The drive bridge's direct input: bytes as typed, for checks that don't go through keys.
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.acted();
        self.send(text.as_bytes().to_vec(), cx);
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = super::font_size(cx);
        // The Code font changes the cell too.
        let family = hyprlayer_ui::fonts::mono().family;
        if self.font != font || self.family != family {
            (self.font, self.family) = (font, family);
            self.invalidate_hover();
            self.metrics = Some(Metrics::new(gpui::px(font), window));
        }
        let metrics = self.metrics.clone().expect("measured above");
        let theme = self.connection.read(cx).terminal_theme();
        let colors = colors(&theme);
        let focused = self.focus.is_focused(window);
        let t = self.screen.terminal();
        let snapshot = self.snapshot.read(
            t,
            &colors,
            self.selection.map(|s| s.span(t)),
            self.link_hover,
            self.preedit.clone(),
            focused,
        );
        let entity = cx.entity();
        let focus = self.focus.clone();
        let laid_out = {
            let (entity, cells) = (entity.clone(), metrics.clone());
            move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
                let (placed, fit) = (cells.place(bounds), cells.fit(bounds.size));
                hyprlayer_ui::track::record("terminal-grid", placed, window, cx);
                if focus.is_focused(window) {
                    window.handle_input(
                        &focus,
                        gpui::ElementInputHandler::new(placed, entity.clone()),
                        cx,
                    );
                }
                let unchanged = {
                    let view = entity.read(cx);
                    view.bounds == Some(placed) && view.fit == Some(fit)
                };
                if !unchanged {
                    let entity = entity.clone();
                    cx.defer(move |cx| entity.update(cx, |this, cx| this.laid_out(bounds, cx)));
                }
            }
        };
        let t = tokens(cx);
        let take = (self.owner == Some(false)).then(|| {
            let view = entity.clone();
            tracked(
                "terminal-take-size",
                div()
                    .id("terminal-take-size")
                    .absolute()
                    .top(zpx(8.0))
                    .right(zpx(12.0))
                    .px(zpx(10.0))
                    .py(zpx(4.0))
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| view.read(cx).take_size(cx))
                    .child("Use this window's size"),
            )
        });
        let drops = self.kind.takes_drops();
        let status = self.error.clone().map(|error| {
            div()
                .absolute()
                .bottom(zpx(8.0))
                .left(zpx(12.0))
                .typed(Type::Meta)
                .text_color(t.bad)
                .child(error)
        });
        tracked(
            "terminal",
            div()
                .id("terminal")
                .key_context("Terminal")
                .track_focus(&self.focus)
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(t.surface)
                .on_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
                .on_scroll(cx.listener(Self::on_scroll))
                .when(drops, |el| {
                    el.on_drop(cx.listener(|this, dropped: &ExternalPaths, _, cx| {
                        this.dropped(dropped.paths().to_vec(), cx)
                    }))
                })
                // Tauri's xterm host: `absolute inset-2` in the pane.
                .child(
                    div()
                        .absolute()
                        .top(zpx(8.0))
                        .left(zpx(8.0))
                        .right(zpx(8.0))
                        .bottom(zpx(8.0))
                        .child(grid(
                            Rc::new(snapshot),
                            colors,
                            metrics,
                            self.shapes.clone(),
                            self.painted.clone(),
                            laid_out,
                        )),
                )
                .children(take)
                .children(status)
                .when(drops, |el| {
                    el.child(hyprlayer_ui::drop::zone(
                        Key::File,
                        "Drop to paste path",
                        cx,
                    ))
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, AppContext as _, Modifiers, MouseMoveEvent, TestAppContext};
    use hyprlayer_core::models::RuntimeEvent;
    use hyprlayer_ui::theme;

    fn moved(terminal: &str, session: Option<&str>) -> RuntimeEvent {
        RuntimeEvent::PtyAgentChanged {
            terminal_id: terminal.into(),
            workstream_id: "w".into(),
            engine_id: "claude-code".into(),
            state: hyprlayer_models::PtyAgentState::Idle,
            provider_session_id: session.map(str::to_string),
            activity: None,
            last_reply: None,
            title: None,
            status: Default::default(),
        }
    }

    /// After `/clear` and a server restart nothing lists the stopped agent, so a Restart resumed
    /// the conversation the tab launched; the tab now keeps the one its agent moved to.
    #[gpui::test]
    fn an_agent_tab_keeps_the_session_its_agent_moved_to(cx: &mut TestAppContext) {
        let _dir = crate::test_support::TempDir::new("hl-terminal-session-test");
        let config =
            crate::config::Config::new("test".into(), _dir.app_paths(), None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            TerminalView::new(
                Kind::Agent {
                    workstream: "w".into(),
                    engine: "claude-code".into(),
                },
                Some("t1".into()),
                None,
                connection,
                io,
                window,
                cx,
            )
        });
        let session = |vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |v, _| v.agent().and_then(|a| a.session))
        };
        view.update(vcx, |v, cx| {
            v.session = Some("opened".into());
            v.follow_agent(&moved("t1", Some("after-clear")), cx);
        });
        assert_eq!(session(vcx).as_deref(), Some("after-clear"));
        view.update(vcx, |v, cx| v.follow_agent(&moved("t2", Some("other")), cx));
        assert_eq!(
            session(vcx).as_deref(),
            Some("after-clear"),
            "another tab's agent"
        );
        view.update(vcx, |v, cx| v.follow_agent(&moved("t1", None), cx));
        assert_eq!(
            session(vcx).as_deref(),
            Some("after-clear"),
            "a report naming none"
        );
    }

    #[gpui::test]
    fn hover_cell_cache_invalidates_on_scroll_follow_output_and_clear(cx: &mut TestAppContext) {
        let _dir = crate::test_support::TempDir::new("hl-terminal-hover-test");
        let config =
            crate::config::Config::new("test".into(), _dir.app_paths(), None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });

        let mut lines = Vec::new();
        lines.push("https://example.com/top".to_string());
        for i in 0..120 {
            lines.push(format!("plain line {i}"));
        }
        lines.push("https://example.com/bottom".to_string());
        let text = lines.join("\n");

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            TerminalView::new(
                Kind::Output { text },
                None,
                None,
                connection,
                io,
                window,
                cx,
            )
        });

        // Two draws: first layout runs `laid_out` -> `start` (resizes & writes output), second paints it.
        let win_size = size(px(500.), px(160.));
        for _ in 0..2 {
            vcx.draw(point(px(0.), px(0.)), win_size, |_, _| {
                div().size_full().flex().child(view.clone())
            });
            vcx.run_until_parked();
        }

        // Locate the cell showing the bottom link and pick two pixel positions inside that same cell.
        let (cell, pos_a, pos_b) = view.read_with(vcx, |v, _| {
            let bounds = v.bounds.expect("bounds populated after draw");
            let metrics = v.metrics.as_ref().expect("metrics populated after draw");
            let (_, rows) = v.screen.size().expect("screen size");
            let link_row = (0..rows)
                .find(|&row| v.link_at((5, row)).is_some())
                .expect("bottom URL must be visible on initial draw");
            let origin_x = bounds.origin.x + metrics.cell.width * 5.0;
            let origin_y = bounds.origin.y + metrics.cell.height * f32::from(link_row);
            let pos_a = point(origin_x + px(1.0), origin_y + px(1.0));
            let pos_b = point(origin_x + px(2.0), origin_y + px(1.0));
            assert_eq!(v.cell_at(pos_a), Some((5, link_row)));
            assert_eq!(v.cell_at(pos_b), Some((5, link_row)));
            ((5, link_row), pos_a, pos_b)
        });

        let move_to = |vcx: &mut gpui::VisualTestContext, pos| {
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    let event = MouseMoveEvent {
                        position: pos,
                        pressed_button: None,
                        modifiers: Modifiers::none(),
                    };
                    v.on_mouse_move(&event, window, cx);
                });
            });
        };

        // 1. Hover the bottom link cell.
        move_to(vcx, pos_a);
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_some()),
            "hovering the link cell must highlight it"
        );
        assert_eq!(view.read_with(vcx, |v, _| v.hover_cell), Some(cell));

        // 2. Keyboard scroll moves plain text under the stationary pointer: `link_hover` clears
        //    immediately before any mouse move, and moving 1px inside the same cell keeps it clear.
        view.update(vcx, |v, cx| v.scroll(-10, cx));
        assert!(
            view.read_with(vcx, |v, _| v.link_at(cell).is_none()),
            "after scrolling up, the cell must hold plain text"
        );
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_none() && v.hover_cell.is_none()),
            "keyboard scroll must clear stale link_hover immediately before mouse movement"
        );
        move_to(vcx, pos_b);
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_none()),
            "moving within the same cell after keyboard scroll must keep link_hover cleared"
        );

        // 3. `follow_output()` jumps back to the bottom link; a 1px move inside the same cell must
        //    re-highlight the link, and calling `follow_output()` while highlighted clears it too.
        view.update(vcx, |v, _| v.follow_output());
        assert!(view.read_with(vcx, |v, _| v.link_at(cell).is_some()));
        move_to(vcx, pos_a);
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_some()),
            "moving within the same cell after follow_output must restore link_hover"
        );
        view.update(vcx, |v, _| v.follow_output());
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_none() && v.hover_cell.is_none()),
            "follow_output must clear link_hover immediately"
        );
        move_to(vcx, pos_b);
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_some()),
            "moving within the same cell after follow_output must restore link_hover again"
        );

        // 4. `clear()` resets the screen and clears `link_hover` immediately before mouse movement.
        view.update(vcx, |v, cx| v.clear(cx));
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_none() && v.hover_cell.is_none()),
            "clear must drop stale link_hover immediately"
        );
        move_to(vcx, pos_a);
        assert!(
            view.read_with(vcx, |v, _| v.link_hover.is_none()),
            "moving within the same cell after clear must keep link_hover cleared"
        );
    }
}
