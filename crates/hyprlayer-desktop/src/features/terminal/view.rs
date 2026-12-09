//! One PTY on screen: its frame stream into a `FrameScreen`, painted by the grid, with keys,
//! mouse, IME, paste and copy sent back.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ghostty_vt::{ActiveScreen, FocusEvent};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Bounds, Context, Entity, EntityInputHandler, ExternalPaths, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Render,
    ScrollDelta, ScrollEvent, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UTF16Selection, Window,
};
use hyprlayer_client::hosts::Target;
use hyprlayer_client::terminal::{drop, FrameScreen};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::{PtyAgentState, PtyLaunchSession, ScriptKind, TerminalTheme};
use hyprlayer_proto::WireError;
use hyprlayer_server::client::{RawTerminalEvent, RpcClient, TerminalStream};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::terminal::{
    grid, keys, select, Colors, Highlight, Metrics, PaintLog, Point, ShapeCache, SnapshotCache,
};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, watch};

use super::detect::{self, AgentState, Tail};
use super::swap::Swap;
use crate::connection::{Connection, Notice};
use crate::effects::{self, Effect};
use crate::io::Io;
use crate::keymap::COMMANDS;
use crate::navigation::{ShellServices, Toast, Tone};
use crate::notifications;
use crate::tabs::kinds::{self, Change, TabPlace, TabUpdate};

#[cfg(feature = "perf-probe")]
macro_rules! probe {
    ($slot:ident, $work:expr) => {
        crate::perf::timed(&crate::perf::$slot, || $work)
    };
}
#[cfg(not(feature = "perf-probe"))]
macro_rules! probe {
    ($slot:ident, $work:expr) => {
        $work
    };
}

/// The browsers' transient-activation window `terminalEngine.ts` gates a program's copy by.
const USER_GESTURE: Duration = Duration::from_secs(5);
/// Set by a test so a gesture never goes stale: a copy then needs a press, not a quick host.
#[cfg(feature = "test-support")]
pub static HOLD_USER_GESTURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Set by a test so a local server's drop takes the remote upload.
#[cfg(feature = "test-support")]
pub static UPLOAD_DROPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const ALTERNATE_SCROLL: u16 = 1007;
const FOCUS_EVENTS: u16 = 1004;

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
    pub(super) fn attached(&self) -> Option<&str> {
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
    pub(super) fn owns_pty(&self) -> bool {
        matches!(
            self,
            Self::Shell { .. } | Self::Agent { .. } | Self::Setup(_)
        )
    }
}

enum Msg {
    Opened {
        generation: u64,
        terminal: String,
        stream: u64,
        resumed: bool,
        session: Option<String>,
        hooked: bool,
    },
    Event(u64, RawTerminalEvent),
    Ended(u64),
    Failed(u64, String),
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

/// What each of Tauri's terminals writes when its program ends; a script's also hides the cursor.
fn exit_notice(kind: &Kind) -> &'static [u8] {
    match kind {
        Kind::Agent { .. } | Kind::Attach { .. } => b"\r\n\x1b[2m[agent exited]\x1b[0m\r\n",
        Kind::Script { .. } => b"\r\n\x1b[2m[process exited]\x1b[0m\r\n\x1b[?25l",
        Kind::Shell { .. } | Kind::Setup(_) | Kind::Output { .. } => {
            b"\r\n\x1b[2m[process exited]\x1b[0m\r\n"
        }
    }
}

/// An agent PTY, whose state its output tells while no hooks report it.
fn watches(kind: &Kind) -> bool {
    matches!(kind, Kind::Agent { .. } | Kind::Attach { .. })
}

/// The stream's own state; a reattach starts a new generation and drops the old one's messages.
#[derive(Default)]
struct Link {
    generation: u64,
    stream: Option<u64>,
    /// The last frame's history count, which a reattach resumes from.
    history: Option<u64>,
    writer: Option<UnboundedSender<Vec<u8>>>,
}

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
    copies: Vec<String>,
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

/// A link in a plain-text token: the URL around `at`, trailing punctuation dropped.
fn url_range(token: &str, at: usize) -> Option<Range<usize>> {
    let start = ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| token.find(scheme))
        .min()?;
    let mut end = token.len();
    while end > start && token[..end].ends_with(['.', ',', ';', ':', ')', ']', '>', '\'', '"']) {
        end -= 1;
    }
    (start..end).contains(&at).then_some(start..end)
}

/// Deferred per-batch work coalesced across one `drain()` wake.
#[derive(Default)]
struct Batch {
    ack: Option<(u64, u64)>,
    tail_dirty: bool,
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
            link_hover: None,
            reporting: None,
            preedit: None,
            last_gesture: None,
            painted: PaintLog::default(),
            frames: 0,
            acked: 0,
            attaches: 0,
            resumes: 0,
            copies: Vec::new(),
            tail,
            quiet: None,
            reported: None,
            _drain: drain,
            _subscriptions: subscriptions,
        }
    }

    /// An app action's launch, carrying its first prompt.
    pub(super) fn with_launch(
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

    /// `restartRef`: ends the agent's PTY, then launches it again with `launch`.
    pub fn relaunch(&mut self, launch: PtyLaunchSession, cx: &mut Context<Self>) {
        if !matches!(self.kind, Kind::Agent { .. }) {
            return;
        }
        self.close(cx);
        self.closed = watch::Sender::new(false);
        self.launch = launch;
        self.terminal = None;
        self.exited = None;
        self.error = None;
        self.link = Link {
            generation: self.link.generation,
            ..Link::default()
        };
        self.clear();
        self.tail = Some(Tail::default());
        self.quiet = None;
        self.reported = None;
        self.start(cx);
        cx.notify();
    }

    /// A launch whose tab isn't shown starts at `DEFAULT_GRID`, as Tauri's does; its first fit resizes it.
    pub(super) fn start_unseen(&mut self, cx: &mut Context<Self>) {
        if !self.started && self.fit.is_none() {
            self.fit = Some((120, 32));
            self.start(cx);
        }
    }

    /// Opens or attaches once the pane has a fit, so the PTY starts at the size it is shown at.
    fn start(&mut self, cx: &mut Context<Self>) {
        if let (Kind::Output { text }, Some((cols, rows))) = (&self.kind, self.fit) {
            self.started = true;
            let _ = self.screen.resize(cols, rows);
            self.screen
                .write(format!("{}\x1b[?25l", text.replace('\n', "\r\n")).as_bytes());
            return;
        }
        let (Some((cols, rows)), Some(client)) = (self.fit, self.client(cx)) else {
            return;
        };
        self.started = true;
        self.link.generation += 1;
        let (generation, tx, kind) = (self.link.generation, self.tx.clone(), self.kind.clone());
        if self.launch.first_prompt.is_some() && super::action::action_launch_fails() {
            let _ = tx.send(Msg::Failed(generation, "The launch was refused.".into()));
            return;
        }
        let (terminal, closed, owned, launch) = (
            self.terminal.clone(),
            self.closed.subscribe(),
            self.kind.owns_pty(),
            self.launch.clone(),
        );
        self.io.handle().spawn(async move {
            let opened = open(&client, kind, terminal, launch, cols, rows).await;
            match opened {
                Ok((terminal, stream, events, session, hooked)) => {
                    let _ = tx.send(Msg::Opened {
                        generation,
                        terminal: terminal.clone(),
                        stream,
                        resumed: false,
                        session,
                        hooked,
                    });
                    let owned = owned.then_some(terminal);
                    relay_until_closed(&client, &tx, generation, events, stream, owned, closed)
                        .await;
                }
                Err(e) => {
                    let _ = tx.send(Msg::Failed(generation, e));
                }
            }
        });
    }

    /// After a reconnect: from the last frame's history count, so the server resends only what follows.
    fn reattach(&mut self, cx: &mut Context<Self>) {
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            if !self.started {
                self.start(cx);
            }
            return;
        };
        if self.exited.is_some() {
            return;
        }
        self.link.generation += 1;
        let (generation, tx, from) = (self.link.generation, self.tx.clone(), self.link.history);
        let (closed, owned) = (self.closed.subscribe(), self.kind.owns_pty());
        self.io.handle().spawn(async move {
            match client.terminal_attach_stream(terminal.clone(), from).await {
                Ok(Some(attached)) => {
                    let stream = attached.stream_id;
                    let _ = tx.send(Msg::Opened {
                        generation,
                        terminal: terminal.clone(),
                        stream,
                        resumed: attached.resumed,
                        session: None,
                        hooked: false,
                    });
                    let owned = owned.then_some(terminal);
                    relay_until_closed(
                        &client,
                        &tx,
                        generation,
                        attached.events,
                        stream,
                        owned,
                        closed,
                    )
                    .await;
                }
                Ok(None) => {
                    let _ = tx.send(Msg::Event(
                        generation,
                        RawTerminalEvent::Exited { code: None },
                    ));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Failed(generation, e.message));
                }
            }
        });
    }

    fn handle(&mut self, msg: Msg, pending: &mut Batch, cx: &mut Context<Self>) {
        match msg {
            Msg::Opened {
                generation,
                terminal,
                stream,
                resumed,
                session,
                hooked,
            } if generation == self.link.generation => {
                if hooked {
                    self.tail = None;
                    self.quiet = None;
                    pending.tail_dirty = false;
                }
                self.link.stream = Some(stream);
                self.session = session.or(self.session.take());
                self.attaches += 1;
                self.resumes += u64::from(resumed);
                self.error = None;
                let key = super::key(&self.kind, Some(&terminal));
                if let Some(place) = self
                    .place
                    .as_mut()
                    .filter(|p| p.spec.key.as_deref() != Some(key.as_str()))
                {
                    place.spec.key = Some(key.clone());
                    kinds::update(
                        place,
                        TabUpdate {
                            key: Some(key),
                            ..Default::default()
                        },
                        cx,
                    );
                }
                cx.emit(Lifecycle::Opened(terminal.clone()));
                self.terminal = Some(terminal);
                self.launch.first_prompt = None;
                if let Some(launched) = self.launched.take() {
                    let _ = launched.send(true);
                }
                // A reattach comes on a new connection, so the old writer's client is gone.
                self.link.writer = self.writer(cx);
                if let Some((cols, rows)) = self.fit {
                    self.resize_pty(cols, rows, cx);
                }
            }
            Msg::Event(generation, event) if generation == self.link.generation => {
                self.apply(event, pending, cx)
            }
            Msg::Failed(generation, error) if generation == self.link.generation => {
                log::warn!("terminal: {error}");
                self.error = Some(error);
                cx.emit(Lifecycle::Failed);
                if self.launch.first_prompt.take().is_some() {
                    if let Some(launched) = self.launched.take() {
                        let _ = launched.send(false);
                    }
                    self.action_failed(cx);
                }
            }
            Msg::Ended(generation) if generation == self.link.generation => {
                self.link.stream = None;
            }
            _ => {}
        }
    }

    fn apply(&mut self, event: RawTerminalEvent, pending: &mut Batch, cx: &mut Context<Self>) {
        match event {
            RawTerminalEvent::Resized { cols, rows, owner } => {
                if owner.is_some() {
                    self.owner = owner;
                }
                let _ = self.screen.resize(cols, rows);
            }
            RawTerminalEvent::Output {
                data,
                offset,
                frame,
            } => {
                #[cfg(feature = "perf-probe")]
                {
                    crate::perf::EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::perf::handled();
                }
                probe!(NS_WRITE, self.screen.write(&data));
                self.frames += 1;
                #[cfg(feature = "perf-probe")]
                crate::perf::terminal_frame(&data);
                if let Some(tail) = self.tail.as_mut() {
                    tail.push_bytes(&data);
                    pending.tail_dirty = true;
                }
                if let Some(seq) = frame {
                    self.link.history = offset;
                    if let Some(stream) = self.link.stream {
                        pending.ack = Some((stream, seq));
                    }
                }
            }
            RawTerminalEvent::Clipboard { data } => {
                let text = B64
                    .decode(data)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok());
                let acted = self.last_gesture.is_some_and(fresh);
                if let Some(text) = text.filter(|_| acted) {
                    effects::run(Effect::Copy { text: text.clone() }, cx);
                    self.copies.push(text);
                }
            }
            RawTerminalEvent::Exited { code } => {
                self.exited = Some(code);
                self.quiet = None;
                pending.tail_dirty = false;
                if let Some(tail) = self.tail.as_mut() {
                    tail.discard_pending();
                    if std::mem::replace(&mut tail.state, AgentState::Idle) != AgentState::Idle {
                        cx.emit(Detected);
                    }
                }
                if (self.terminal.as_deref()).is_some_and(|t| Swap::holds(t, cx)) {
                    self.swapping = true;
                } else {
                    self.screen.write(exit_notice(&self.kind));
                }
                cx.emit(Lifecycle::Exited);
            }
        }
    }

    fn finish_batch(&mut self, pending: Batch, cx: &mut Context<Self>) {
        if pending.tail_dirty {
            probe!(NS_STATE, self.flush_state(cx));
        }
        if let Some((stream, seq)) = pending.ack {
            if let Some(client) = self.client(cx) {
                self.acked = seq;
                probe!(NS_ACK, {
                    self.io.handle().spawn(async move {
                        let _ = client.terminal_frame_ack(stream, seq).await;
                    })
                });
            }
        }
    }

    /// `releaseExits`: a restarted agent keeps its terminal id, so its view reattaches from the start.
    fn follow_swap(&mut self, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.as_deref() else {
            return;
        };
        if Swap::holds(terminal, cx) {
            self.swapping = true;
            return;
        }
        let resumed = Swap::resumed(terminal, cx);
        if !std::mem::take(&mut self.swapping) || *self.closed.borrow() {
            return;
        }
        if resumed {
            self.attach_relaunched(cx);
        } else if self.exited.is_some() {
            self.screen.write(exit_notice(&self.kind));
            cx.notify();
        }
    }

    /// `onDetectEvent`: strips ANSI, updates state, and resets the quiet timer once per batch.
    fn flush_state(&mut self, cx: &mut Context<Self>) {
        let Some(tail) = self.tail.as_mut() else {
            return;
        };
        tail.flush();
        self.settle(false, cx);
        self.quiet = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(detect::QUIET).await;
            let _ = this.update(cx, |this, cx| this.settle(true, cx));
        }));
    }

    /// `recompute`: a change repaints the dot, and a block notifies.
    fn settle(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let engine = self.detect_engine(cx);
        let Some(tail) = self.tail.as_mut() else {
            return;
        };
        if !tail.settle(&engine, quiet) {
            return;
        }
        let blocked = tail.state == AgentState::Blocked;
        cx.emit(Detected);
        if blocked {
            self.notify_blocked(&engine, cx);
        }
    }

    /// `rt.engine.id`: an attached PTY's engine is its listing's.
    fn detect_engine(&self, cx: &App) -> String {
        match &self.kind {
            Kind::Attach { terminal } => (self.place.as_ref())
                .zip(cx.try_global::<crate::services::Services>())
                .and_then(|(place, services)| services.pty_agent(&place.workstream, terminal, cx))
                .map(|a| a.engine_id)
                .unwrap_or_default(),
            kind => kind.engine().to_string(),
        }
    }

    /// The server reports only hooked agents, so its first report for this PTY retires the regex.
    fn follow_agent(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        if !watches(&self.kind) {
            return;
        }
        if let RuntimeEvent::PtyAgentChanged {
            terminal_id,
            engine_id,
            state,
            ..
        } = event
        {
            if self.terminal.as_deref() == Some(terminal_id.as_str()) {
                if *state != PtyAgentState::Exited {
                    self.come_back(cx);
                }
                self.reported_state(engine_id, *state, cx);
            }
        }
    }

    /// `reconcilePtyAgents`: a report missed while the link was down still gets its blocked edge.
    fn reconcile_agent(&mut self, cx: &mut Context<Self>) {
        if !watches(&self.kind) {
            return;
        }
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            return;
        };
        let listed = self
            .io
            .spawn(async move { client.list_pty_agents(None).await });
        cx.spawn(async move |this, cx| {
            let agent = (listed.await.ok().and_then(Result::ok).into_iter().flatten())
                .find(|a| a.terminal_id == terminal && a.state != PtyAgentState::Exited);
            if let Some(a) = agent {
                let _ = this.update(cx, |this, cx| {
                    this.come_back(cx);
                    if a.hooked {
                        this.reported_state(&a.engine_id, a.state, cx)
                    }
                });
            }
        })
        .detach();
    }

    /// `onAgentTerminalBack`: the server runs this terminal again, so an ended view reattaches.
    pub fn come_back(&mut self, cx: &mut Context<Self>) -> bool {
        if (self.exited.is_none() && self.error.is_none()) || *self.closed.borrow() {
            return false;
        }
        self.attach_relaunched(cx);
        true
    }

    pub(crate) fn stream_generation(&self) -> u64 {
        self.link.generation
    }

    pub(crate) fn follow_restart(&mut self, previous: u64, cx: &mut Context<Self>) {
        // The new process can be announced before GPUI handles the old stream's exit.
        if self.link.generation == previous && !*self.closed.borrow() {
            self.attach_relaunched(cx);
        }
    }

    fn attach_relaunched(&mut self, cx: &mut Context<Self>) {
        self.exited = None;
        self.error = None;
        self.link = Link {
            generation: self.link.generation,
            ..Link::default()
        };
        self.clear();
        self.tail = watches(&self.kind).then(Tail::default);
        self.quiet = None;
        self.reported = None;
        self.reattach(cx);
        cx.notify();
    }

    fn reported_state(&mut self, engine: &str, state: PtyAgentState, cx: &mut Context<Self>) {
        if self.tail.take().is_some() {
            self.quiet = None;
            cx.emit(Detected);
        }
        let blocked = |s: PtyAgentState| {
            matches!(
                s,
                PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
            )
        };
        let was = self.reported.replace(state);
        if blocked(state) && !was.is_some_and(blocked) {
            self.notify_blocked(engine, cx);
        }
    }

    /// Left open, an action's tab would relaunch a bare CLI without its prompt.
    fn action_failed(&self, cx: &mut App) {
        let Some(place) = &self.place else {
            return;
        };
        let Some(nav) = cx
            .try_global::<ShellServices>()
            .and_then(|s| s.nav.upgrade())
        else {
            return;
        };
        let settings = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.app_settings(cx));
        let label = super::kind::engine_label(self.kind.engine(), settings.as_ref());
        let toast = Toast::new(format!("{} didn't start", place.spec.title), Tone::Bad).body(
            format!("{label} failed to launch. Check that it is installed."),
        );
        nav.update(cx, |n, cx| n.show_toast(toast, cx));
        kinds::request(place, Change::Close, cx);
    }

    /// `maybeNotifyBlocked`: only for a tab's agent, with the window out of focus.
    fn notify_blocked(&self, engine: &str, cx: &mut App) {
        let Some(place) = &self.place else {
            return;
        };
        let Some(services) = cx.try_global::<crate::services::Services>() else {
            return;
        };
        if notifications::window_active(cx) {
            return;
        }
        let settings = services.app_settings(cx);
        let Some(ws) = (settings.as_ref())
            .is_none_or(|s| s.multiplexer.notify_on_blocked)
            .then(|| services.workstream(&place.workstream, cx))
            .flatten()
        else {
            return;
        };
        let label = super::kind::engine_label(engine, settings.as_ref());
        let from = notifications::Source {
            id: &ws.item.id,
            title: &ws.item.title,
        };
        notifications::needs_attention(settings.as_ref(), from, &label, cx);
    }

    /// The PTY it shows, once opened.
    pub fn terminal_id(&self) -> Option<&str> {
        self.terminal.as_deref()
    }

    /// An unhooked agent's state as its output reads; `None` while hooks report it.
    pub fn detected(&self) -> Option<AgentState> {
        self.tail.as_ref().map(|t| t.state)
    }

    /// One write in flight per PTY, anything typed meanwhile batched behind it (`terminalInput.ts`).
    fn writer(&self, cx: &App) -> Option<UnboundedSender<Vec<u8>>> {
        let (client, terminal) = (self.client(cx)?, self.terminal.clone()?);
        let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
        self.io.handle().spawn(async move {
            while let Some(mut bytes) = rx.recv().await {
                while let Ok(more) = rx.try_recv() {
                    bytes.extend(more);
                }
                if let Err(e) = client
                    .terminal_write(terminal.clone(), B64.encode(&bytes))
                    .await
                {
                    log::warn!("terminal write failed: {}", e.message);
                }
            }
        });
        Some(tx)
    }

    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() || self.exited.is_some() {
            return;
        }
        if self.link.writer.is_none() {
            self.link.writer = self.writer(cx);
        }
        if let Some(writer) = &self.link.writer {
            let _ = writer.send(bytes);
        }
    }

    /// Typing or a press: the user is here, so a program's copy may land.
    fn acted(&mut self) {
        self.last_gesture = Some(Instant::now());
    }

    fn resize_pty(&self, cols: u16, rows: u16, cx: &App) {
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            return;
        };
        let agent = matches!(self.kind, Kind::Agent { .. });
        self.io.handle().spawn(async move {
            let done = if agent {
                client.agent_resize(terminal, cols, rows).await
            } else {
                client.terminal_resize(terminal, cols, rows).await
            };
            if let Err(e) = done {
                log::debug!("terminal resize failed: {}", e.message);
            }
        });
    }

    /// Focus and typing claim the size only from a desktop that can't ask for it (`terminal_focus`).
    fn claim(&self, cx: &App) {
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            return;
        };
        self.io.handle().spawn(async move {
            let _ = client.terminal_focus(terminal).await;
        });
    }

    /// "Use this window's size": the fit first, then the take that applies it.
    pub fn take_size(&self, cx: &App) {
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            return;
        };
        let fit = self.fit;
        let agent = matches!(self.kind, Kind::Agent { .. });
        self.io.handle().spawn(async move {
            if !client.server_features().size_owner {
                return;
            }
            if let Some((cols, rows)) = fit {
                let _ = if agent {
                    client.agent_resize(terminal.clone(), cols, rows).await
                } else {
                    client.terminal_resize(terminal.clone(), cols, rows).await
                };
            }
            // server-compat: gated on size_owner
            let _ = client.terminal_take_size(terminal).await;
        });
    }

    fn report_focus(&mut self, event: FocusEvent) {
        if !self
            .screen
            .terminal()
            .mode_get(FOCUS_EVENTS)
            .unwrap_or(false)
        {
            return;
        }
        if let Ok(bytes) = ghostty_vt::encode_focus(event) {
            if let Some(writer) = &self.link.writer {
                let _ = writer.send(bytes);
            }
        }
    }

    /// Called from the grid's paint with its bounds: records where its cells sit, follows a changed fit.
    fn laid_out(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let Some(metrics) = &self.metrics else { return };
        let (fit, placed) = (metrics.fit(bounds.size), metrics.place(bounds));
        self.bounds = Some(placed);
        if self.fit == Some(fit) {
            return;
        }
        self.fit = Some(fit);
        if !self.started {
            self.start(cx);
        } else if matches!(self.kind, Kind::Output { .. }) {
            let _ = self.screen.resize(fit.0, fit.1);
        } else {
            self.resize_pty(fit.0, fit.1, cx);
        }
        // Output fills its screen here, after this frame painted it; nothing else asks for the next.
        if matches!(self.kind, Kind::Output { .. }) {
            cx.notify();
        }
    }

    fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let (bounds, m) = (self.bounds?, self.metrics.as_ref()?);
        let (cols, rows) = self.screen.size().ok()?;
        let local = position - bounds.origin;
        let col = (local.x / m.cell.width)
            .floor()
            .clamp(0.0, f32::from(cols - 1)) as u16;
        let row = (local.y / m.cell.height)
            .floor()
            .clamp(0.0, f32::from(rows - 1)) as u16;
        Some((col, row))
    }

    fn screen_point(&self, (col, row): (u16, u16)) -> Point {
        Point {
            row: hyprlayer_ui::terminal::viewport_top(self.screen.terminal()) + usize::from(row),
            col,
        }
    }

    /// Whether the program takes this pointer event; Shift (and Option on macOS) keeps it ours.
    fn program_mouse(&self, modifiers: &Modifiers) -> bool {
        let forced = modifiers.shift || (cfg!(target_os = "macos") && modifiers.alt);
        !forced
            && self
                .screen
                .terminal()
                .mouse_tracking_enabled()
                .unwrap_or(false)
    }

    fn mouse_bytes(
        &self,
        action: keys::MouseAction,
        button: Option<MouseButton>,
        wheel: Option<bool>,
        modifiers: &Modifiers,
        position: gpui::Point<Pixels>,
        window: &Window,
    ) -> Option<Vec<u8>> {
        let (bounds, m) = (self.bounds?, self.metrics.as_ref()?);
        let scale = window.scale_factor();
        let local = position - bounds.origin;
        let device = |p: Pixels| (f32::from(p) * scale).max(0.0);
        keys::encode_mouse(
            self.screen.terminal(),
            action,
            button,
            wheel,
            modifiers,
            (device(local.x), device(local.y)),
            (
                device(bounds.size.width) as u32,
                device(bounds.size.height) as u32,
            ),
            (device(m.cell.width) as u32, device(m.cell.height) as u32),
        )
    }

    fn link_at(&self, (col, row): (u16, u16)) -> Option<(String, Highlight)> {
        let t = self.screen.terminal();
        match t.viewport_link_target(col, u32::from(row)).ok()?? {
            ghostty_vt::LinkTarget::Uri(uri) => Some((
                uri,
                Highlight {
                    row,
                    start: col,
                    end: col,
                },
            )),
            ghostty_vt::LinkTarget::Text { text, clicked_byte } => {
                let range = url_range(&text, clicked_byte)?;
                let region = t
                    .viewport_link_regions(col, u32::from(row), url_range)
                    .ok()?
                    .into_iter()
                    .find(|r| r.row == row)?;
                Some((
                    text[range].to_string(),
                    Highlight {
                        row,
                        start: region.start_col,
                        end: region.end_col,
                    },
                ))
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.key(&event.keystroke, event.is_held, cx) {
            cx.stop_propagation();
        }
    }

    /// Whether the view took the key; plain text is left to the input handler, and an unencoded
    /// chord to the app's keymap.
    fn key(&mut self, k: &Keystroke, held: bool, cx: &mut Context<Self>) -> bool {
        let m = &k.modifiers;
        if let Some(key) = clipboard(k) {
            self.acted();
            if key == "c" {
                self.copy(cx);
            } else {
                self.paste(cx);
            }
            return true;
        }
        let alt = self.screen.terminal().active_screen().ok() == Some(ActiveScreen::Alternate);
        if m.shift && !alt && !m.control && !m.platform {
            let page = i64::from(
                self.screen
                    .size()
                    .map(|s| s.1)
                    .unwrap_or(24)
                    .saturating_sub(1),
            );
            let delta = match k.key.as_str() {
                "pageup" => Some(-page),
                "pagedown" => Some(page),
                "home" => Some(i64::MIN / 2),
                "end" => Some(i64::MAX / 2),
                _ => None,
            };
            if let Some(delta) = delta {
                self.scroll(delta as isize, cx);
                return true;
            }
        }
        if m.platform {
            return false;
        }
        self.acted();
        if keys::types_text(self.screen.terminal(), k) {
            return false;
        }
        let Some(bytes) = keys::encode_key(self.screen.terminal(), k, held) else {
            return false;
        };
        self.follow_output();
        self.send(bytes, cx);
        cx.notify();
        true
    }

    /// Input goes to the program: the view returns to its output and drops a selection the output
    /// may change under.
    fn follow_output(&mut self) {
        self.selection = None;
        self.screen.terminal_mut().scroll_viewport_bottom();
    }

    fn scroll(&mut self, rows: isize, cx: &mut Context<Self>) {
        self.screen.terminal_mut().scroll_viewport_delta(rows);
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection.map(|s| s.text(self.screen.terminal())) {
            if !text.is_empty() {
                effects::run(Effect::Copy { text }, cx);
            }
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = keys::paste(self.screen.terminal(), text);
        self.follow_output();
        self.send(bytes, cx);
    }

    /// Pastes the dropped paths, once a remote server holds copies of the files.
    fn dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !uploads(self.connection.read(cx).target()) {
            let local: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            return self.paste_text(&drop::paste_text(&local), cx);
        }
        let workstream = match &self.kind {
            Kind::Shell { workstream } | Kind::Agent { workstream, .. } => Some(workstream.clone()),
            _ => self.place.as_ref().map(|p| p.workstream.clone()),
        };
        let (Some(client), Some(workstream)) = (self.client(cx), workstream) else {
            return drop_failed(
                "This terminal can't take files from this machine.".into(),
                cx,
            );
        };
        let reply = self
            .io
            .spawn(async move { drop::uploaded(&client, &workstream, &paths).await });
        cx.spawn(async move |this, cx| {
            let uploaded = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| match uploaded {
                Ok(text) => this.paste_text(&text, cx),
                Err(e) => drop_failed(e.message, cx),
            });
        })
        .detach();
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.acted();
        self.claim(cx);
        if self.program_mouse(&e.modifiers) {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Press,
                Some(e.button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.reporting = Some(e.button);
                self.send(bytes, cx);
            }
            return;
        }
        if e.button == MouseButton::Middle {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = cx.read_from_primary().and_then(|i| i.text()) {
                let bytes = keys::paste(self.screen.terminal(), &text);
                self.send(bytes, cx);
            }
            return;
        }
        if e.button != MouseButton::Left {
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            return;
        };
        let at = self.screen_point(cell);
        let unit = match e.click_count {
            1 => select::Unit::Cell,
            2 => select::Unit::Word,
            _ => select::Unit::Line,
        };
        self.pressed_at = Some(at);
        self.dragging = true;
        self.selection = (unit != select::Unit::Cell).then_some(select::Selection {
            anchor: at,
            head: at,
            unit,
        });
        cx.notify();
    }

    fn on_mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reporting {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Motion,
                Some(button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        if !self.dragging && self.program_mouse(&e.modifiers) {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Motion,
                None,
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            return;
        };
        if self.dragging && e.pressed_button == Some(MouseButton::Left) {
            let head = self.screen_point(cell);
            let anchor = self.pressed_at.unwrap_or(head);
            let unit = self.selection.map_or(select::Unit::Cell, |s| s.unit);
            if head != anchor || unit != select::Unit::Cell {
                self.selection = Some(select::Selection { anchor, head, unit });
                cx.notify();
            }
            return;
        }
        let hover = self.link_at(cell).map(|(_, h)| h);
        if hover != self.link_hover {
            self.link_hover = hover;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.reporting.take().is_some() {
            if let Some(bytes) = self.mouse_bytes(
                keys::MouseAction::Release,
                Some(e.button),
                None,
                &e.modifiers,
                e.position,
                window,
            ) {
                self.send(bytes, cx);
            }
            return;
        }
        if !std::mem::take(&mut self.dragging) || e.button != MouseButton::Left {
            return;
        }
        let Some(cell) = self.cell_at(e.position) else {
            return;
        };
        let clicked = self.pressed_at.take() == Some(self.screen_point(cell)) && e.click_count == 1;
        if clicked {
            self.selection = None;
            if let Some((url, _)) = self.link_at(cell) {
                crate::effects::open_link(url, cx);
            }
        } else {
            // X11 and Wayland's middle-click paste reads the primary selection.
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = self.selection.map(|s| s.text(self.screen.terminal())) {
                crate::effects::run(crate::effects::Effect::CopyPrimary { text }, cx);
            }
        }
        cx.notify();
    }

    fn on_scroll(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &self.metrics else { return };
        let lines = match e.delta {
            ScrollDelta::Lines(d) => d.y,
            ScrollDelta::Pixels(d) => d.y / m.cell.height,
        };
        let steps = lines.round() as i32;
        if steps == 0 {
            return;
        }
        let up = steps > 0;
        if self.program_mouse(&e.modifiers) {
            for _ in 0..steps.unsigned_abs() {
                if let Some(bytes) = self.mouse_bytes(
                    keys::MouseAction::Press,
                    None,
                    Some(up),
                    &e.modifiers,
                    e.position,
                    window,
                ) {
                    self.send(bytes, cx);
                }
            }
            return;
        }
        let t = self.screen.terminal();
        let alt = t.active_screen().ok() == Some(ActiveScreen::Alternate);
        if alt && t.mode_get(ALTERNATE_SCROLL).unwrap_or(false) {
            let arrow = if up { "up" } else { "down" };
            let k = gpui::Keystroke::parse(arrow).expect("an arrow key");
            let bytes: Vec<u8> = (0..steps.unsigned_abs())
                .filter_map(|_| keys::encode_key(t, &k, false))
                .flatten()
                .collect();
            self.send(bytes, cx);
            return;
        }
        self.scroll(-(steps as isize), cx);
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

    /// `Clear output`: a full reset of the screen and its history, as xterm's `reset()`.
    pub fn clear(&mut self) {
        self.screen.write(b"\x1bc");
        self.selection = None;
    }

    /// The drive bridge's direct input: bytes as typed, for checks that don't go through keys.
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.acted();
        self.send(text.as_bytes().to_vec(), cx);
    }
}

/// A bound chord the shown, focused terminal takes before the keymap: its copy and paste, and what
/// the Tauri app's xterm consumes. `terminal.*` stays the app's, as that app keeps ctrl+_ for zoom.
fn program_wins(keystroke: &Keystroke, context: &[gpui::KeyContext], cx: &App) -> bool {
    if !context.iter().any(|c| c.contains("Terminal")) {
        return false;
    }
    let (bindings, _) = cx
        .key_bindings()
        .borrow()
        .bindings_for_input(std::slice::from_ref(keystroke), context);
    let bound = bindings.first().is_some_and(|binding| {
        !COMMANDS
            .iter()
            .any(|c| c.id.starts_with("terminal.") && (c.action)().partial_eq(binding.action()))
    });
    bound && (clipboard(keystroke).is_some() || xterm_takes(keystroke))
}

/// Whether `Keyboard.ts`'s `evaluateKeyboardEvent` turns the key into input, so the Tauri app's
/// keymap never sees it.
fn xterm_takes(k: &Keystroke) -> bool {
    let (m, key) = (&k.modifiers, k.key.as_str());
    if m.platform {
        return false;
    }
    let named = matches!(
        key,
        "escape"
            | "tab"
            | "enter"
            | "backspace"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "insert"
            | "delete"
    ) || key
        .strip_prefix('f')
        .is_some_and(|n| n.parse::<u8>().is_ok());
    let control = m.control
        && !m.shift
        && !m.alt
        && (matches!(
            key,
            "space" | "3" | "4" | "5" | "6" | "7" | "8" | "[" | "\\" | "]"
        ) || (key.len() == 1 && key.as_bytes()[0].is_ascii_lowercase()));
    // Option composes text on macOS; elsewhere Alt sends ESC and the key.
    let alt = m.alt && !cfg!(target_os = "macos");
    named || control || alt
}

/// The terminal's own copy (`c`) and paste (`v`) chords.
fn clipboard(k: &Keystroke) -> Option<&str> {
    let m = &k.modifiers;
    let chord = if cfg!(target_os = "macos") {
        m.platform && !m.control && !m.alt && !m.shift
    } else {
        m.control && m.shift && !m.alt && !m.platform
    };
    (chord && matches!(k.key.as_str(), "c" | "v")).then_some(k.key.as_str())
}

/// The PTY's id, its stream, and the provider session an agent's launch reported.
/// The PTY, its stream, the provider session an agent launch reported, and whether hooks report it.
type Opened = (String, u64, TerminalStream, Option<String>, bool);

async fn open(
    client: &RpcClient,
    kind: Kind,
    terminal: Option<String>,
    launch: PtyLaunchSession,
    cols: u16,
    rows: u16,
) -> Result<Opened, String> {
    let wire = |e: hyprlayer_proto::WireError| e.message;
    if let Some(terminal) = terminal {
        let attached = client
            .terminal_attach_stream(terminal.clone(), None)
            .await
            .map_err(wire)?;
        match attached {
            Some(attached) => {
                return Ok((terminal, attached.stream_id, attached.events, None, false))
            }
            // As `TerminalTab.tsx` does, a restored shell whose PTY ended starts a fresh one.
            None if matches!(kind, Kind::Shell { .. }) => {}
            None => return Err(format!("terminal {terminal} has ended")),
        }
    }
    let fresh = |(terminal, stream, events)| (terminal, stream, events, None, false);
    match kind {
        Kind::Shell { workstream } => client
            .terminal_open_stream(workstream, cols, rows)
            .await
            .map(fresh)
            .map_err(wire),
        Kind::Agent { workstream, engine } => {
            let (launched, stream, events) = client
                .pty_launch_stream(workstream, engine, launch, cols, rows)
                .await
                .map_err(wire)?;
            Ok((
                launched.terminal_id,
                stream,
                events,
                launched.provider_session_id,
                launched.hooked,
            ))
        }
        // As `ScriptRunView` with no attach id: the server stops a Run already up first.
        Kind::Script { workstream, kind } => client
            .script_run_stream(workstream, kind, cols, rows)
            .await
            .map(fresh)
            .map_err(wire),
        Kind::Attach { terminal } => Err(format!("terminal {terminal} has no id to attach")),
        Kind::Setup(SetupCommand::Shell(command)) => client
            .spawn_shell_terminal_stream(command, cols, rows)
            .await
            .map(fresh)
            .map_err(wire),
        Kind::Setup(SetupCommand::Cli(args)) => client
            .spawn_cli_terminal_stream(args, cols, rows)
            .await
            .map(fresh)
            .map_err(wire),
        Kind::Output { .. } => Err("output has no PTY".into()),
    }
}

async fn relay(tx: &UnboundedSender<Msg>, generation: u64, mut events: TerminalStream) {
    while let Some(event) = events.recv_raw().await {
        #[cfg(feature = "perf-probe")]
        if matches!(event, RawTerminalEvent::Output { .. }) {
            crate::perf::arrived();
        }
        if tx.send(Msg::Event(generation, event)).is_err() {
            return;
        }
    }
    let _ = tx.send(Msg::Ended(generation));
}

/// Relays until the stream ends or the tab closes; a close ends the stream, and the PTY if `owned`.
/// The view's drop alone ends nothing, so a relaunch can reattach.
async fn relay_until_closed(
    client: &RpcClient,
    tx: &UnboundedSender<Msg>,
    generation: u64,
    events: TerminalStream,
    stream: u64,
    owned: Option<String>,
    mut closed: watch::Receiver<bool>,
) {
    // Closed first: once the view drops, `relay` returns at its next event, which would win at random.
    tokio::select! {
        biased;
        Ok(()) = async { closed.wait_for(|closed| *closed).await.map(drop) } => {
            end(client, Some(stream), owned).await
        }
        _ = relay(tx, generation, events) => {}
    }
}

async fn end(client: &RpcClient, stream: Option<u64>, terminal: Option<String>) {
    if let Some(stream) = stream {
        let _ = client.cancel_stream(stream).await;
    }
    if let Some(terminal) = terminal {
        let _ = client.terminal_close(terminal).await;
    }
}

/// An attached agent that isn't running is closed too, so its spawner can't resume it into the
/// tab a person closed; an unreadable list leaves it.
pub(super) async fn close_if_stopped(client: &RpcClient, terminal: String) {
    let running = (client.list_pty_agents(None).await)
        .map(|agents| agents.iter().any(|a| a.terminal_id == terminal))
        .unwrap_or(true);
    if !running {
        let _ = client.terminal_close(terminal).await;
    }
}

/// Everything that arrived since the last wake in one update, so a burst of frames paints once.
async fn drain(
    this: gpui::WeakEntity<TerminalView>,
    mut rx: UnboundedReceiver<Msg>,
    cx: &mut gpui::AsyncApp,
) {
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }
        let updated = this.update(cx, |this, cx| {
            let mut pending = Batch::default();
            for msg in batch {
                this.handle(msg, &mut pending, cx);
            }
            this.finish_batch(pending, cx);
            cx.notify();
        });
        if updated.is_err() {
            return;
        }
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.preedit.as_ref().map(|p| 0..p.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = None;
        self.acted();
        self.follow_output();
        self.send(text.as_bytes().to_vec(), cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    /// The cursor's cell, where the platform puts the candidate window.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let m = self.metrics.as_ref()?;
        let t = self.screen.terminal();
        let (x, y) = (t.cursor_x().ok()?, t.cursor_y().ok()?);
        Some(Bounds::new(
            gpui::point(
                element.origin.x + m.cell.width * f32::from(x),
                element.origin.y + m.cell.height * f32::from(y),
            ),
            m.cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = super::font_size(cx);
        // The Code font changes the cell too.
        let family = hyprlayer_ui::fonts::mono().family;
        if self.font != font || self.family != family {
            (self.font, self.family) = (font, family);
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

fn uploads(target: &Target) -> bool {
    #[cfg(feature = "test-support")]
    if UPLOAD_DROPS.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    matches!(target, Target::Remote(_))
}

fn drop_failed(message: String, cx: &mut App) {
    if let Some(nav) = cx
        .try_global::<ShellServices>()
        .and_then(|s| s.nav.upgrade())
    {
        let toast = Toast::new("Couldn't drop the files", Tone::Bad).body(message);
        nav.update(cx, |n, cx| n.show_toast(toast, cx));
    }
}

fn fresh(gesture: Instant) -> bool {
    #[cfg(feature = "test-support")]
    if HOLD_USER_GESTURE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    gesture.elapsed() < USER_GESTURE
}
