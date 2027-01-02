//! One server connection as an entity: connect, announce, relay runtime events, pace reconnects.
//! Sockets and timers run on the io thread and report over one channel drained on the foreground.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, EventEmitter, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::client_identity::ClientIdentity;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::ssh::Ssh;
use hyprlayer_client::supervisor::{self, Outcome};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::TerminalTheme;
use hyprlayer_server::client::GapPacer;
use hyprlayer_server::events::{REVISIONS_IN_STREAM, TARGETED_EVENTS, TRANSCRIPT_SYNC};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::config::{Config, colorfgbg, env_overlay};
use crate::error::UiError;
use crate::io::Io;

const RECONNECT_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
const RECONNECT_STEADY: Duration = Duration::from_secs(30);

/// Why paced retries stopped: only the user can clear these (`reconnect.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    Protocol,
    SignIn,
}

impl Halt {
    fn for_code(code: &str) -> Option<Self> {
        match code {
            "protocol_version_mismatch" => Some(Self::Protocol),
            "remote_sign_in_cancelled" => Some(Self::SignIn),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// The launch attempt, before anything has failed.
    Connecting,
    Connected {
        outdated: bool,
    },
    /// The link dropped after it was up; `error` is the latest reconnect's failure.
    Lost {
        error: Option<UiError>,
    },
    /// It never came up.
    Blocked {
        title: String,
        error: UiError,
    },
}

#[derive(Clone, Debug)]
pub enum Notice {
    Connected,
    Lost,
    Runtime(Arc<RuntimeEvent>),
    EventsMissed,
}

impl EventEmitter<Notice> for Connection {}

/// The window became active again.
pub struct Focused;

impl EventEmitter<Focused> for Connection {}

enum Msg {
    Attached {
        generation: u64,
        client: Arc<RpcClient>,
        outdated: bool,
        transcript_sync: bool,
    },
    Failed {
        generation: u64,
        title: String,
        error: UiError,
    },
    TransientDrop {
        generation: u64,
    },
    Event(u64, RuntimeEvent),
    Missed(u64),
    Ended(u64),
    ReconnectDue(u64),
}

pub struct Connection {
    config: Arc<Config>,
    io: Io,
    tx: UnboundedSender<Msg>,
    status: Status,
    client: Option<Arc<RpcClient>>,
    last_features: Option<hyprlayer_proto::Features>,
    /// Bumped per attempt; messages from an older attempt's client are dropped.
    generation: u64,
    attempting: bool,
    halted: Option<Halt>,
    /// The launch connect never asks; a sign-in it needed gets one asking attempt after.
    signed_in_after_launch: bool,
    /// A user's retry pressed while another attempt ran.
    retry_queued: bool,
    pacer: Option<JoinHandle<()>>,
    /// Bumped whenever a pacer is cancelled or replaced so queued ticks from older pacers are dropped.
    pacer_gen: u64,
    /// Next index in `RECONNECT_DELAYS`; only advances once a failed attempt schedules the next retry.
    pacer_step: usize,
    transient_drops: u32,
    terminal: TerminalTheme,
    transcript_sync: bool,
    connects: u64,
    gaps: u64,
    _drain: Task<()>,
}

impl Connection {
    pub fn new(config: Config, io: Io, terminal: TerminalTheme, cx: &mut Context<Self>) -> Self {
        let (tx, mut rx) = unbounded_channel();
        let drain = cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    return;
                }
            }
        });
        Self {
            config: Arc::new(config),
            io,
            tx,
            status: Status::Connecting,
            client: None,
            last_features: None,
            generation: 0,
            attempting: false,
            halted: None,
            signed_in_after_launch: false,
            retry_queued: false,
            pacer: None,
            pacer_gen: 0,
            pacer_step: 0,
            transient_drops: 0,
            terminal,
            transcript_sync: false,
            connects: 0,
            gaps: 0,
            _drain: drain,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn starting(&self) -> bool {
        matches!(self.status, Status::Connecting) && self.transient_drops == 0
    }

    pub fn client(&self) -> Option<Arc<RpcClient>> {
        self.client.clone()
    }

    pub fn server_features(&self) -> Option<hyprlayer_proto::Features> {
        self.client
            .as_ref()
            .map(|client| client.server_features())
            .or(self.last_features)
    }

    pub fn antigravity_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().antigravity_harness)
    }

    pub fn antigravity_lead_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().antigravity_lead)
    }

    pub fn merge_line_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().merge_line)
    }

    pub fn skills_sh_filters_supported(&self) -> bool {
        self.client()
            .is_none_or(|client| client.server_features().skills_sh_filters)
    }

    pub fn helper_agent_settings_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().helper_agent_settings)
    }

    pub fn chat_agent_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().chat_agent)
    }

    pub fn agent_protections_supported(&self) -> bool {
        self.client()
            .is_some_and(|client| client.server_features().agent_protections)
    }

    pub fn server_os(&self) -> &str {
        self.client
            .as_deref()
            .and_then(RpcClient::server_os)
            .unwrap_or(std::env::consts::OS)
    }

    /// The generation reads must match to count as current; `None` unless connected.
    pub fn live_generation(&self) -> Option<u64> {
        self.client.as_ref().map(|_| self.generation)
    }

    pub fn terminal_theme(&self) -> TerminalTheme {
        self.terminal
    }

    pub fn target(&self) -> &Target {
        &self.config.target
    }

    #[cfg(feature = "test-support")]
    pub fn set_target_for_test(&mut self, target: Target, cx: &mut Context<Self>) {
        let mut cfg = (*self.config).clone();
        cfg.target = target;
        self.config = Arc::new(cfg);
        cx.notify();
    }

    /// The id this client announces, which the server puts on its turns.
    pub fn identity(&self) -> &ClientIdentity {
        &self.config.identity
    }

    pub fn identifier(&self) -> &str {
        &self.config.identifier
    }

    pub fn attempting(&self) -> bool {
        self.attempting
    }

    pub fn halted(&self) -> Option<Halt> {
        self.halted
    }

    /// The handle that may ask the user, for runs a button started.
    pub fn ssh(&self) -> &Ssh {
        &self.config.ssh
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn transcript_sync(&self) -> bool {
        self.transcript_sync
    }

    /// Successful attaches.
    pub fn connects(&self) -> u64 {
        self.connects
    }

    /// `EventsMissed` notices relayed.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// A launch, paced or focus attempt. Only one after a drop may ask; a halt holds them all.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if self.halted.is_some() {
            return;
        }
        let ask = matches!(self.status, Status::Lost { .. });
        self.attempt(ask, cx);
    }

    /// The user pressed something that disproves the failure shown (Sign in, a passing test, an
    /// install): one attempt that may ask, clearing any halt.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if self.client.is_some() {
            return;
        }
        if self.attempting {
            self.retry_queued = true;
            return;
        }
        self.halted = None;
        self.attempt(true, cx);
    }

    fn attempt(&mut self, ask: bool, cx: &mut Context<Self>) {
        if self.attempting || self.client.is_some() {
            return;
        }
        self.stop_pacer();
        self.attempting = true;
        self.generation += 1;
        cx.notify();
        let (generation, tx, config, terminal) = (
            self.generation,
            self.tx.clone(),
            self.config.clone(),
            self.terminal,
        );
        self.io.handle().spawn(async move {
            let paths = &config.paths;
            let ssh = if ask {
                config.ssh.clone()
            } else {
                config.ssh.batch()
            };
            let mut retries = 0u32;
            let msg = loop {
                let outcome = supervisor::connect(
                    &config.target,
                    &paths.config,
                    &paths.data,
                    &paths.log,
                    &ssh,
                )
                .await;
                match outcome {
                    Outcome::Connected { client, outdated } => {
                        match attach(&client, &config, terminal, outdated).await {
                            Ok(transcript_sync) => {
                                // WHY: sent before the relay starts, so its `Ended` cannot overtake the attach.
                                let _ = tx.send(Msg::Attached {
                                    generation,
                                    client: client.clone(),
                                    outdated,
                                    transcript_sync,
                                });
                                relay(&tx, generation, &client);
                                return;
                            }
                            Err(AttachError::Disconnected) if retries < 2 => {
                                retries += 1;
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                            Err(AttachError::Disconnected) => {
                                break Msg::TransientDrop { generation };
                            }
                            Err(AttachError::Incompatible(error)) => {
                                break Msg::Failed {
                                    generation,
                                    title: "Can't use this server".into(),
                                    error,
                                };
                            }
                        }
                    }
                    Outcome::Blocked { title, error } => {
                        break Msg::Failed {
                            generation,
                            title,
                            error: error.into(),
                        };
                    }
                }
            };
            let _ = tx.send(msg);
        });
    }

    /// Theme changes reach the server as `set_terminal_theme`/`set_terminal_color_scheme` do.
    pub fn set_terminal(&mut self, terminal: TerminalTheme, cx: &mut Context<Self>) {
        if terminal == self.terminal {
            return;
        }
        let flipped = terminal.dark != self.terminal.dark;
        self.terminal = terminal;
        cx.notify();
        let Some(client) = self.client.clone() else {
            return;
        };
        self.io.handle().spawn(async move {
            if flipped {
                let overlay = [colorfgbg(terminal.dark)].into();
                let (overlay_res, ()) = tokio::join!(
                    client.set_env_overlay(overlay),
                    send_theme(&client, terminal)
                );
                if let Err(e) = overlay_res {
                    log::warn!("could not send the colour scheme: {}", e.message);
                }
            } else {
                send_theme(&client, terminal).await;
            }
        });
    }

    pub fn set_foreground(&self, foreground: bool) {
        if let Some(client) = self.client.clone() {
            self.io.handle().spawn(async move {
                let _ = client.set_foreground(foreground).await;
            });
        }
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Attached {
                generation,
                client,
                outdated,
                transcript_sync,
            } if generation == self.generation => {
                log::info!("attached to {}", self.config.target.name());
                self.attempting = false;
                self.retry_queued = false;
                self.halted = None;
                self.stop_pacer();
                self.pacer_step = 0;
                self.transient_drops = 0;
                self.last_features = Some(client.server_features());
                self.client = Some(client);
                self.transcript_sync = transcript_sync;
                self.connects += 1;
                self.status = Status::Connected { outdated };
                cx.emit(Notice::Connected);
                cx.notify();
            }
            Msg::Failed {
                generation,
                title,
                error,
            } if generation == self.generation => {
                self.attempting = false;
                self.transient_drops = 0;
                let halt = Halt::for_code(&error.code);
                let launch_sign_in = error.code == "remote_sign_in_required"
                    && matches!(self.status, Status::Connecting)
                    && !self.signed_in_after_launch;
                self.status = match &self.status {
                    Status::Lost { .. } => Status::Lost { error: Some(error) },
                    _ => Status::Blocked { title, error },
                };
                if let Some(halt) = halt {
                    log::error!(
                        "stopped retrying ({halt:?}): only the user can clear this failure"
                    );
                    self.halted = Some(halt);
                    self.stop_pacer();
                    self.pacer_step = 0;
                }
                let immediate = match (std::mem::take(&mut self.retry_queued), launch_sign_in) {
                    (true, _) => {
                        self.retry(cx);
                        true
                    }
                    // The launch could not ask for anything; now the window can (`signInAfterLaunch`).
                    (false, true) => {
                        self.signed_in_after_launch = true;
                        self.attempt(true, cx);
                        true
                    }
                    (false, false) => false,
                };
                if !immediate && self.halted.is_none() {
                    self.schedule_pacer();
                }
                cx.notify();
            }
            Msg::TransientDrop { generation } if generation == self.generation => {
                self.attempting = false;
                if matches!(self.status, Status::Connecting) {
                    self.transient_drops = self.transient_drops.saturating_add(1);
                    if self.transient_drops >= 5 {
                        self.status = Status::Blocked {
                            title: "Hyprlayer cannot start".into(),
                            error: UiError {
                                code: "server_unavailable".into(),
                                message: "The Hyprlayer server stopped while connecting.".into(),
                                remedy: Some(
                                    "Hyprlayer will keep retrying, or choose Relaunch.".into(),
                                ),
                            },
                        };
                    }
                }
                if std::mem::take(&mut self.retry_queued) {
                    self.retry(cx);
                } else if self.halted.is_none() {
                    self.pacer_step = 0;
                    self.schedule_pacer();
                }
                cx.notify();
            }
            Msg::Event(generation, event) if self.is_live(generation) => {
                cx.emit(Notice::Runtime(Arc::new(event)));
            }
            Msg::Missed(generation) if self.is_live(generation) => {
                log::warn!("runtime events were missed; re-reading");
                self.gaps += 1;
                cx.emit(Notice::EventsMissed);
            }
            Msg::Ended(generation) if self.is_live(generation) => {
                log::warn!("the server connection is lost; reconnecting");
                self.client = None;
                self.halted = None;
                self.status = Status::Lost { error: None };
                self.pacer_step = 0;
                self.schedule_pacer();
                cx.emit(Notice::Lost);
                cx.notify();
            }
            Msg::ReconnectDue(pacer_gen) if pacer_gen == self.pacer_gen => {
                self.pacer = None;
                self.connect(cx);
            }
            _ => {}
        }
    }

    fn is_live(&self, generation: u64) -> bool {
        generation == self.generation && self.client.is_some()
    }

    fn stop_pacer(&mut self) {
        self.pacer_gen = self.pacer_gen.wrapping_add(1);
        if let Some(pacer) = self.pacer.take() {
            pacer.abort();
        }
    }

    /// Schedules the next single retry step; does not advance while an attempt is in flight.
    fn schedule_pacer(&mut self) {
        self.stop_pacer();
        let pacer_gen = self.pacer_gen;
        let delay = reconnect_delay(self.pacer_step);
        self.pacer_step = self.pacer_step.saturating_add(1);
        let tx = self.tx.clone();
        self.pacer = Some(self.io.handle().spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(Msg::ReconnectDue(pacer_gen));
        }));
    }
}

fn reconnect_delay(step: usize) -> Duration {
    RECONNECT_DELAYS
        .get(step)
        .copied()
        .unwrap_or(RECONNECT_STEADY)
}

/// One relay per client, retiring with it: `take_events` is one-shot per connection.
fn relay(tx: &UnboundedSender<Msg>, generation: u64, client: &Arc<RpcClient>) {
    let mut events = client
        .take_events()
        .expect("a fresh client still holds its event stream");
    let mut gaps = GapPacer::new(client.events_missed());
    let missed = tx.clone();
    tokio::spawn(async move {
        while gaps.next().await {
            if missed.send(Msg::Missed(generation)).is_err() {
                return;
            }
        }
    });
    let tx = tx.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if tx.send(Msg::Event(generation, event)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::Ended(generation));
    });
}

enum AttachError {
    Disconnected,
    Incompatible(UiError),
}

async fn attach(
    client: &RpcClient,
    config: &Config,
    terminal: TerminalTheme,
    outdated: bool,
) -> Result<bool, AttachError> {
    let overlay = env_overlay(&config.target, terminal.dark);
    log::info!(
        "sending the server {}",
        overlay.keys().cloned().collect::<Vec<_>>().join(", ")
    );
    let identity = &config.identity;
    let capabilities: Vec<String> = TARGETED_EVENTS
        .into_iter()
        .chain([REVISIONS_IN_STREAM])
        .map(str::to_string)
        .collect();
    let (root, overlay_res, (), announced) = tokio::join!(
        client.worktree_root(),
        client.set_env_overlay(overlay),
        send_theme(client, terminal),
        client.announce_client(
            identity.client_id.clone(),
            identity.device.clone(),
            capabilities,
        ),
    );
    if let Err(e) = root {
        if e.code == "server_disconnected" {
            if !outdated {
                log::warn!("the server disconnected during attach; retrying");
                return Err(AttachError::Disconnected);
            }
            return Err(AttachError::Incompatible(
                supervisor::incompatible_server_error(match &config.target {
                    Target::LocalProfile(data) => data,
                    Target::Own | Target::Remote(_) => &config.paths.data,
                })
                .into(),
            ));
        }
        log::warn!("could not fetch the worktree root: {}", e.message);
    }
    if let Err(e) = overlay_res {
        log::warn!("could not send the environment overlay: {}", e.message);
    }
    Ok(match announced {
        Ok(announced) => {
            let on = announced.features.iter().any(|f| f == TRANSCRIPT_SYNC);
            log::info!(
                "announced this client as {}; transcript sync {}",
                identity.device,
                if on { "on" } else { "off" }
            );
            on
        }
        Err(e) if matches!(e.code.as_str(), "unsupported_command" | "invalid_request") => false,
        Err(e) => {
            log::warn!("announcing this client failed: {}", e.message);
            false
        }
    })
}

async fn send_theme(client: &RpcClient, theme: TerminalTheme) {
    if !client.server_features().screen_frames {
        return;
    }
    // server-compat: gated on screen_frames
    if let Err(e) = client.terminal_theme(theme).await {
        log::warn!("could not send the terminal theme: {}", e.message);
    }
}
