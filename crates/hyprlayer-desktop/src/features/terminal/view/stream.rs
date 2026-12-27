//! PTY stream lifecycle: opening, reattaching, relaying frames, batch drain and resizing.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ghostty_vt::Terminal;
use gpui::{App, Bounds, Context, Keystroke, Pixels};
use hyprlayer_models::PtyLaunchSession;
use hyprlayer_server::client::{RawTerminalEvent, RpcClient, TerminalStream};
use hyprlayer_ui::terminal::keys;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use super::agent::watches;
use super::input::fresh;
use super::{Detected, Kind, Lifecycle, SetupCommand, TerminalView};
use crate::effects::{self, Effect};
use crate::features::terminal::action;
use crate::features::terminal::detect::AgentState;
use crate::features::terminal::swap::Swap;
use crate::tabs::kinds::{self, TabUpdate};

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

pub(super) enum Msg {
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

fn exit_notice(kind: &Kind) -> &'static [u8] {
    match kind {
        Kind::Agent { .. } | Kind::Attach { .. } => b"\r\n\x1b[2m[agent exited]\x1b[0m\r\n",
        Kind::Script { .. } => b"\r\n\x1b[2m[process exited]\x1b[0m\r\n\x1b[?25l",
        Kind::Shell { .. } | Kind::Setup(_) | Kind::Output { .. } => {
            b"\r\n\x1b[2m[process exited]\x1b[0m\r\n"
        }
    }
}

/// The stream's own state; a reattach starts a new generation and drops the old one's messages.
#[derive(Default)]
pub(super) struct Link {
    pub(super) generation: u64,
    pub(super) stream: Option<u64>,
    /// The last frame's history count, which a reattach resumes from.
    pub(super) history: Option<u64>,
    pub(super) writer: Option<UnboundedSender<Vec<u8>>>,
    typing: Typing,
}

pub(super) enum Typed {
    Key(Keystroke, bool),
    Text(Vec<u8>),
    Paste(String),
}

impl Typed {
    fn encode(self, t: &Terminal) -> Vec<u8> {
        match self {
            Self::Key(k, held) => keys::encode_key(t, &k, held).unwrap_or_default(),
            Self::Text(bytes) => bytes,
            Self::Paste(text) => keys::paste(t, &text),
        }
    }
}

enum Typing {
    AwaitingModes(Vec<Typed>),
    Sent,
    Dropped,
}

impl Default for Typing {
    fn default() -> Self {
        Self::AwaitingModes(Vec::new())
    }
}

impl Typing {
    fn drop_held(&mut self) {
        if matches!(self, Self::AwaitingModes(_)) {
            *self = Self::Dropped;
        }
    }

    fn hold_again(&mut self) {
        if matches!(self, Self::Dropped) {
            *self = Self::default();
        }
    }
}

/// Deferred per-batch work coalesced across one `drain()` wake.
#[derive(Default)]
struct Batch {
    ack: Option<(u64, u64)>,
    screen_changed: bool,
}

/// The PTY a relaunch replaces, ended once its replacement's launch returns.
struct Retiring {
    closed: watch::Sender<bool>,
    stream: Option<u64>,
    terminal: Option<String>,
}

impl Retiring {
    async fn end(self, client: &RpcClient) {
        self.closed.send_replace(true);
        end(client, self.stream, self.terminal).await;
    }
}

/// A launch resuming a named conversation replaces, on the server, the agent that holds it and
/// takes over its row; closing that agent first would drop the row before the launch reads it.
fn hands_over(launch: &PtyLaunchSession) -> bool {
    launch.resume && launch.session_id.is_some()
}

impl TerminalView {
    /// `restartRef`: launches the agent again with `launch`, and ends its PTY.
    pub fn relaunch(&mut self, launch: PtyLaunchSession, cx: &mut Context<Self>) {
        if !matches!(self.kind, Kind::Agent { .. }) {
            return;
        }
        let retiring = match hands_over(&launch) && self.fit.is_some() && self.client(cx).is_some()
        {
            true => Some(self.retire()),
            false => {
                self.close(cx);
                None
            }
        };
        self.closed = watch::Sender::new(false);
        self.launch = launch;
        self.terminal = None;
        self.exited = None;
        self.error = None;
        self.link = Link {
            generation: self.link.generation,
            ..Link::default()
        };
        self.clear(cx);
        self.detected = Some(AgentState::default());
        self.quiet = None;
        self.reported = None;
        self.launch_replacing(retiring, cx);
        cx.notify();
    }

    /// Lets go of the PTY without ending it: its stream's messages stop counting.
    fn retire(&mut self) -> Retiring {
        self.link.generation += 1;
        Retiring {
            closed: std::mem::replace(&mut self.closed, watch::Sender::new(false)),
            stream: self.link.stream.take(),
            terminal: self.terminal.clone().filter(|_| self.kind.owns_pty()),
        }
    }

    pub(in crate::features::terminal) fn start_unseen(&mut self, cx: &mut Context<Self>) {
        if !self.started && self.fit.is_none() {
            self.fit = Some((120, 32));
            self.start(cx);
        }
    }

    /// Opens or attaches once the pane has a fit, so the PTY starts at the size it is shown at.
    fn start(&mut self, cx: &mut Context<Self>) {
        self.launch_replacing(None, cx);
    }

    fn launch_replacing(&mut self, retiring: Option<Retiring>, cx: &mut Context<Self>) {
        if let (Kind::Output { text }, Some((cols, rows))) = (&self.kind, self.fit) {
            self.started = true;
            self.link.typing = Typing::Dropped;
            let _ = self.screen.resize(cols, rows);
            self.screen
                .write(format!("{}\x1b[?25l", text.replace('\n', "\r\n")).as_bytes());
            self.invalidate_hover();
            return;
        }
        let (Some((cols, rows)), Some(client)) = (self.fit, self.client(cx)) else {
            return;
        };
        self.started = true;
        self.link.typing.hold_again();
        self.link.generation += 1;
        let (generation, tx, kind) = (self.link.generation, self.tx.clone(), self.kind.clone());
        if self.launch.first_prompt.is_some() && action::action_launch_fails() {
            let _ = tx.send(Msg::Failed(generation, "The launch was refused.".into()));
            if let Some(old) = retiring {
                self.io
                    .handle()
                    .spawn(async move { old.end(&client).await });
            }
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
            if let Some(old) = retiring {
                old.end(&client).await;
            }
            match opened {
                // As a reattach to it reads: the agent exited, which a Restart resumes.
                Ok(None) => {
                    let exited = RawTerminalEvent::Exited { code: None };
                    let _ = tx.send(Msg::Event(generation, exited));
                }
                Ok(Some((terminal, stream, events, session, hooked))) => {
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
    pub(super) fn reattach(&mut self, cx: &mut Context<Self>) {
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            if !self.started {
                self.start(cx);
            }
            return;
        };
        if self.exited.is_some() {
            return;
        }
        self.link.typing.hold_again();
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
                    self.detected = None;
                    self.quiet = None;
                    pending.screen_changed = false;
                }
                self.link.stream = Some(stream);
                if let Some(session) = session {
                    self.follow_session(&session, cx);
                }
                self.attaches += 1;
                self.resumes += u64::from(resumed);
                self.error = None;
                let key = super::super::key(&self.kind, Some(&terminal));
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
                self.link.typing.drop_held();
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
                self.invalidate_hover();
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
                self.invalidate_hover();
                probe!(NS_WRITE, self.screen.write(&data));
                self.frames += 1;
                #[cfg(feature = "perf-probe")]
                crate::perf::terminal_frame(&data);
                self.send_held(cx);
                pending.screen_changed |= self.detected.is_some();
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
                    #[cfg(any(
                        debug_assertions,
                        feature = "drive-bridge",
                        feature = "test-support"
                    ))]
                    {
                        const MAX_RECORDED_COPIES: usize = 64;
                        effects::run(Effect::Copy { text: text.clone() }, cx);
                        if self.copies.len() >= MAX_RECORDED_COPIES {
                            self.copies.pop_front();
                        }
                        self.copies.push_back(text);
                    }
                    #[cfg(not(any(
                        debug_assertions,
                        feature = "drive-bridge",
                        feature = "test-support"
                    )))]
                    effects::run(Effect::Copy { text }, cx);
                }
            }
            RawTerminalEvent::Exited { code } => {
                self.exited = Some(code);
                self.link.typing.drop_held();
                self.quiet = None;
                pending.screen_changed = false;
                let was = self.detected.as_mut().map(std::mem::take);
                if was.is_some_and(|was| was != AgentState::Idle) {
                    cx.emit(Detected);
                }
                if (self.terminal.as_deref()).is_some_and(|t| Swap::holds(t, cx)) {
                    self.swapping = true;
                } else {
                    self.invalidate_hover();
                    self.screen.write(exit_notice(&self.kind));
                }
                cx.emit(Lifecycle::Exited);
            }
        }
    }

    fn finish_batch(&mut self, pending: Batch, cx: &mut Context<Self>) {
        if pending.screen_changed {
            probe!(NS_STATE, self.flush_state(cx));
        }
        if let Some((stream, seq)) = pending.ack
            && let Some(client) = self.client(cx)
        {
            self.acked = seq;
            probe!(NS_ACK, {
                self.io.handle().spawn(async move {
                    let _ = client.terminal_frame_ack(stream, seq).await;
                })
            });
        }
    }

    /// `releaseExits`: a restarted agent keeps its terminal id, so its view reattaches from the start.
    pub(super) fn follow_swap(&mut self, cx: &mut Context<Self>) {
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
            self.invalidate_hover();
            self.screen.write(exit_notice(&self.kind));
            cx.notify();
        }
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
        self.clear(cx);
        self.detected = watches(&self.kind).then(AgentState::default);
        self.quiet = None;
        self.reported = None;
        self.reattach(cx);
        cx.notify();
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

    pub(super) fn take_typed(&mut self, typed: Typed, cx: &mut Context<Self>) {
        match &mut self.link.typing {
            Typing::AwaitingModes(held) => held.push(typed),
            Typing::Sent => {
                let bytes = typed.encode(self.screen.terminal());
                self.send(bytes, cx);
            }
            Typing::Dropped => {}
        }
    }

    fn send_held(&mut self, cx: &mut Context<Self>) {
        if let Typing::AwaitingModes(held) = std::mem::replace(&mut self.link.typing, Typing::Sent)
        {
            let t = self.screen.terminal();
            let bytes = held.into_iter().flat_map(|typed| typed.encode(t)).collect();
            self.send(bytes, cx);
        }
    }

    pub(super) fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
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
    pub(super) fn claim(&self, cx: &App) {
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

    /// Called from the grid's paint with its bounds: records where its cells sit, follows a changed fit.
    pub(super) fn laid_out(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let Some(metrics) = &self.metrics else { return };
        let (fit, placed) = (metrics.fit(bounds.size), metrics.place(bounds));
        self.bounds = Some(placed);
        if self.fit == Some(fit) {
            return;
        }
        self.fit = Some(fit);
        let unfed = matches!(self.kind, Kind::Output { .. }) || self.exited.is_some();
        if !self.started {
            self.start(cx);
        } else if unfed {
            self.invalidate_hover();
            let _ = self.screen.resize(fit.0, fit.1);
        } else {
            self.resize_pty(fit.0, fit.1, cx);
        }
        // Output fills its screen here, after this frame painted it; nothing else asks for the next.
        if unfed {
            cx.notify();
        }
    }
}

/// The PTY, its stream, the provider session an agent launch reported, and whether hooks report it.
type Opened = (String, u64, TerminalStream, Option<String>, bool);

/// `None`: the restored agent's PTY has ended.
async fn open(
    client: &RpcClient,
    kind: Kind,
    terminal: Option<String>,
    launch: PtyLaunchSession,
    cols: u16,
    rows: u16,
) -> Result<Option<Opened>, String> {
    if let Some(terminal) = terminal {
        let attached = client
            .terminal_attach_stream(terminal.clone(), None)
            .await
            .map_err(|e| e.message)?;
        match attached {
            Some(attached) => {
                return Ok(Some((
                    terminal,
                    attached.stream_id,
                    attached.events,
                    None,
                    false,
                )));
            }
            // As `TerminalTab.tsx` does, a restored shell whose PTY ended starts a fresh one.
            None if matches!(kind, Kind::Shell { .. }) => {}
            None => return Ok(None),
        }
    }
    open_fresh(client, kind, launch, cols, rows).await.map(Some)
}

async fn open_fresh(
    client: &RpcClient,
    kind: Kind,
    launch: PtyLaunchSession,
    cols: u16,
    rows: u16,
) -> Result<Opened, String> {
    let wire = |e: hyprlayer_proto::WireError| e.message;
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
        Kind::Setup(SetupCommand::LeadCodexSignIn) => client
            .spawn_lead_codex_sign_in_stream(cols, rows)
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

pub(super) async fn end(client: &RpcClient, stream: Option<u64>, terminal: Option<String>) {
    if let Some(stream) = stream {
        let _ = client.cancel_stream(stream).await;
    }
    if let Some(terminal) = terminal {
        let _ = client.terminal_close(terminal).await;
    }
}

/// An attached agent that isn't running is closed too, so its spawner can't resume it into the
/// tab a person closed; an unreadable list leaves it.
pub(in crate::features::terminal) async fn close_if_stopped(client: &RpcClient, terminal: String) {
    let running = (client.list_pty_agents(None).await)
        .map(|agents| agents.iter().any(|a| a.terminal_id == terminal))
        .unwrap_or(true);
    if !running {
        let _ = client.terminal_close(terminal).await;
    }
}

/// Everything that arrived since the last wake in one update, so a burst of frames paints once.
pub(super) async fn drain(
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
