//! One subscription to the runtime's event broadcast, fanned out to every
//! connected client as an unsolicited control frame.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use hyprlayer_core::{HyprlayerRuntime, RuntimeEvent};
use hyprlayer_models::{Asking, ClientRef, TerminalTheme, UiRequest};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::outbound::{Collapse, EventPush, EventScope, Outbound};

/// Kinds a released desktop cannot decode; a connection gets one only if it announced it.
pub const TARGETED_EVENTS: [&str; 18] = [
    "SessionRevised",
    "SessionReset",
    "SessionViewers",
    "AccountChanged",
    "GoalChanged",
    "PtyAgentChanged",
    "UiRequested",
    "WorkstreamsChanged",
    "LeadQueueChanged",
    "LeadThreadsChanged",
    "MergeLineChanged",
    "SessionWorking",
    "SessionGlance",
    "WorkstreamArchiving",
    "SettingsChanged",
    "ProjectAddWaiting",
    // Session rows, not runtime events.
    "permissionResolved",
    "questionAnswered",
];
/// Reported by `announce_client` when this server targets them.
pub const TRANSCRIPT_SYNC: &str = "transcript_sync";
/// Announced by a client whose streams carry their sessions' commits, so it hears no revision with turns for them.
pub const REVISIONS_IN_STREAM: &str = "revisions_in_stream";

/// What one connection decodes, read as each row goes out: an announce can follow a stream's open.
#[derive(Clone, Default)]
pub struct Decoder {
    clients: Clients,
    conn: Option<u64>,
}

impl Decoder {
    pub(crate) fn new(clients: Clients, conn: Option<u64>) -> Self {
        Self { clients, conn }
    }

    /// A targeted kind this connection never announced.
    pub fn withholds(&self, kind: &str) -> bool {
        TARGETED_EVENTS.contains(&kind) && !self.conn.is_some_and(|c| self.clients.decodes(c, kind))
    }
}

/// A display-only identity (ADR-0009): it attributes and targets, and grants nothing.
struct Announced {
    client: ClientRef,
    capabilities: HashSet<String>,
}

struct Conn {
    outbound: Outbound,
    /// Events lost in the current episode of not draining.
    dropped: Dropped,
    announced: Option<Announced>,
    watching: HashSet<String>,
    /// The workstream whose worktree changes this connection hears.
    worktree: Option<String>,
    /// The token an agent connection announced; such a connection hears no events.
    agent: Option<String>,
    /// Sessions one of this connection's streams carries, with how many.
    streamed: HashMap<String, usize>,
    terminal_theme: Option<TerminalTheme>,
}

impl Conn {
    fn receives(&self, audience: &Audience) -> bool {
        if self.agent.is_some() {
            return false;
        }
        let announced = |kind: &str| {
            self.announced
                .as_ref()
                .is_some_and(|a| a.capabilities.contains(kind))
        };
        match audience {
            Audience::Everyone => true,
            Audience::Watchers(kind, session_id) => {
                self.watching.contains(session_id) && announced(kind)
            }
            Audience::Revision { session_id, turns } => {
                self.watching.contains(session_id)
                    && announced("SessionRevised")
                    && !(*turns
                        && announced(REVISIONS_IN_STREAM)
                        && self.streamed.contains_key(session_id))
            }
            Audience::Announced(kind) => announced(kind),
            Audience::Driver(kind, client) => {
                announced(kind)
                    && (self.announced.as_ref()).is_some_and(|a| a.client.client_id == *client)
            }
            Audience::Worktree(id) => self.worktree.as_deref() == Some(id),
        }
    }
}

enum Audience {
    Everyone,
    /// Announced connections watching this session.
    Watchers(&'static str, String),
    /// A `SessionRevised`'s watchers, less those whose stream of it already carries its turns.
    Revision {
        session_id: String,
        turns: bool,
    },
    /// Announced connections, whatever they watch.
    Announced(&'static str),
    Driver(&'static str, String),
    /// Connections watching this workstream's worktree, announced or not: every desktop decodes it.
    Worktree(String),
}

/// The outbound queues of every connected client, keyed by connection id.
#[derive(Clone)]
pub struct Clients {
    inner: Arc<Mutex<HashMap<u64, Conn>>>,
    unattended: Arc<Notify>,
    attended: watch::Sender<bool>,
    told: Arc<Mutex<VecDeque<(String, UiRequest)>>>,
}

impl Default for Clients {
    fn default() -> Self {
        let (attended, _) = watch::channel(false);
        Self {
            inner: Arc::default(),
            unattended: Arc::new(Notify::new()),
            attended,
            told: Arc::default(),
        }
    }
}

const TOLD: usize = 32;

impl Clients {
    pub(crate) fn gone_drivers(&self) -> HashSet<String> {
        let clients = self.lock();
        let told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        let drivers = told.iter().map(|(driver, _)| driver);
        drivers
            .filter(|d| !connected(&clients, d))
            .cloned()
            .collect()
    }

    pub(crate) fn take_unheard(&self, gone: &HashSet<String>) -> Vec<UiRequest> {
        let clients = self.lock();
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        let (unheard, kept): (VecDeque<_>, _) = (told.drain(..))
            .partition(|(driver, _)| gone.contains(driver) && !connected(&clients, driver));
        *told = kept;
        unheard.into_iter().map(|(_, ask)| ask).collect()
    }

    pub fn register(&self, conn: u64, outbound: Outbound) {
        self.lock().insert(
            conn,
            Conn {
                outbound,
                dropped: Dropped::default(),
                announced: None,
                watching: HashSet::new(),
                worktree: None,
                agent: None,
                streamed: HashMap::new(),
                terminal_theme: None,
            },
        );
    }

    /// Held while one of the connection's streams carries the session's rows.
    pub(crate) fn stream_rows(&self, conn: u64, session_id: &str) -> StreamedRows {
        if let Some(client) = self.lock().get_mut(&conn) {
            *client.streamed.entry(session_id.to_string()).or_default() += 1;
        }
        StreamedRows {
            clients: self.clone(),
            conn,
            session_id: session_id.to_string(),
        }
    }

    /// Returns the sessions the connection watched, whose viewers may have changed.
    pub fn unregister(&self, conn: u64) -> Vec<String> {
        let mut clients = self.lock();
        let Some(outbound) = clients.remove(&conn) else {
            return Vec::new();
        };
        self.note_departure(&clients, outbound.announced.is_some());
        drop(clients);
        if outbound.dropped.any() {
            tracing::warn!("conn {conn}: closed having dropped {}", outbound.dropped);
        }
        outbound.watching.into_iter().collect()
    }

    /// Returns the sessions whose viewers changed: every one this connection watches.
    pub fn announce(&self, conn: u64, client: ClientRef, capabilities: Vec<String>) -> Vec<String> {
        let mut clients = self.lock();
        let Some(outbound) = clients.get_mut(&conn) else {
            return Vec::new();
        };
        outbound.announced = Some(Announced {
            client,
            capabilities: capabilities.into_iter().collect(),
        });
        self.attended
            .send_if_modified(|attended| !std::mem::replace(attended, true));
        outbound.watching.iter().cloned().collect()
    }

    pub fn tag_agent(&self, conn: u64, token: String) {
        if let Some(outbound) = self.lock().get_mut(&conn) {
            outbound.agent = Some(token);
        }
    }

    pub fn agent_token(&self, conn: u64) -> Option<String> {
        self.lock().get(&conn)?.agent.clone()
    }

    pub fn terminal_size(&self, conn: u64) -> bool {
        self.lock()
            .get(&conn)
            .is_some_and(|c| c.outbound.terminal_size())
    }

    pub fn screen_frames(&self, conn: u64) -> bool {
        self.lock()
            .get(&conn)
            .is_some_and(|c| c.outbound.screen_frames())
    }

    pub fn size_owner(&self, conn: u64) -> bool {
        self.lock()
            .get(&conn)
            .is_some_and(|c| c.outbound.size_owner())
    }

    pub fn supports_harness(&self, conn: u64, harness: hyprlayer_models::Harness) -> bool {
        self.lock()
            .get(&conn)
            .is_some_and(|c| c.outbound.supports_harness(harness))
    }

    pub fn supports_lead_harness(&self, conn: u64, harness: hyprlayer_models::Harness) -> bool {
        self.lock()
            .get(&conn)
            .is_some_and(|c| c.outbound.supports_lead_harness(harness))
    }

    pub fn terminal_theme(&self, conn: u64) -> Option<TerminalTheme> {
        self.lock().get(&conn)?.terminal_theme
    }

    pub fn set_terminal_theme(&self, conn: u64, theme: TerminalTheme) {
        if let Some(client) = self.lock().get_mut(&conn) {
            client.terminal_theme = Some(theme);
        }
    }

    pub fn decodes(&self, conn: u64, kind: &str) -> bool {
        self.lock()
            .get(&conn)
            .and_then(|c| c.announced.as_ref())
            .is_some_and(|a| a.capabilities.contains(kind))
    }

    pub fn client_ref(&self, conn: u64) -> Option<ClientRef> {
        let clients = self.lock();
        Some(clients.get(&conn)?.announced.as_ref()?.client.clone())
    }

    /// Replaces the watched set; returns the sessions whose viewers changed.
    pub fn watch(&self, conn: u64, sessions: HashSet<String>) -> Vec<String> {
        let mut clients = self.lock();
        let Some(outbound) = clients.get_mut(&conn) else {
            return Vec::new();
        };
        let previous = std::mem::replace(&mut outbound.watching, sessions);
        // Only announced watchers are viewers.
        if outbound.announced.is_none() {
            return Vec::new();
        }
        previous
            .symmetric_difference(&outbound.watching)
            .cloned()
            .collect()
    }

    pub fn watch_worktree(&self, conn: u64, workstream_id: Option<String>) {
        if let Some(outbound) = self.lock().get_mut(&conn) {
            outbound.worktree = workstream_id;
        }
    }

    pub fn watched_worktrees(&self) -> HashSet<String> {
        self.lock()
            .values()
            .filter_map(|o| o.worktree.clone())
            .collect()
    }

    /// Announced watchers, one per client id, sorted by device.
    pub fn viewers(&self, session_id: &str) -> Vec<ClientRef> {
        let mut viewers: Vec<ClientRef> = self
            .lock()
            .values()
            .filter(|o| o.watching.contains(session_id))
            .filter_map(|o| o.announced.as_ref().map(|a| a.client.clone()))
            .collect();
        viewers.sort_by(|a, b| (&a.device, &a.client_id).cmp(&(&b.device, &b.client_id)));
        let mut seen = HashSet::new();
        viewers.retain(|v| seen.insert(v.client_id.clone()));
        viewers
    }

    pub fn send_viewers(&self, sessions: &[String]) {
        for session_id in sessions {
            let viewers = self.viewers(session_id);
            self.send_event(RuntimeEvent::SessionViewers {
                session_id: session_id.clone(),
                viewers,
            });
        }
    }

    /// Non-blocking on purpose: a client that has stopped draining loses the
    /// event, and a client that reads `EventsMissed` is told so in order.
    pub fn send_event(&self, event: RuntimeEvent) {
        let kind = event_kind(&event);
        let heard = audience(&event);
        let scope = scope(&event).map(Arc::new);
        // Serialized once, and only if some queue has room for it.
        let event = &event;
        let mut json: Option<Option<String>> = None;
        let mut clients = self.lock();
        let audience = match heard {
            Audience::Driver(kind, _) if !clients.values().any(|c| c.receives(&heard)) => {
                Audience::Announced(kind)
            }
            heard => heard,
        };
        if let (Audience::Driver(_, driver), RuntimeEvent::UiRequested { request }) =
            (&audience, event)
        {
            let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
            told.push_back((driver.clone(), request.clone()));
            if told.len() > TOLD {
                told.pop_front();
            }
        }
        let mut lost_announced = false;
        clients.retain(|conn, client| {
            if !client.receives(&audience) {
                return true;
            }
            let slot = &mut json;
            let pushed = client.outbound.push_event(scope.as_ref(), move || {
                cached(slot, || {
                    serde_json::to_string(event)
                        .inspect_err(|e| {
                            tracing::warn!("{kind} runtime event is not serializable: {e}")
                        })
                        .ok()
                })
            });
            match pushed {
                EventPush::Queued => {
                    if client.dropped.any() {
                        let dropped = std::mem::take(&mut client.dropped);
                        tracing::info!("conn {conn}: draining again after dropping {dropped}");
                    }
                    true
                }
                EventPush::Closed => {
                    lost_announced |= client.announced.is_some();
                    false
                }
                EventPush::Dropped => {
                    if !client.dropped.any() {
                        tracing::warn!("conn {conn}: event queue full; dropping runtime events, starting with {kind}");
                    }
                    client.dropped.add(kind);
                    true
                }
            }
        });
        self.note_departure(&clients, lost_announced);
    }

    /// The forwarder fell behind the runtime. A lag carries only a count, so
    /// every connection that hears events is told: one may have needed them.
    pub fn missed(&self, count: u64) {
        for client in self.lock().values().filter(|c| c.agent.is_none()) {
            client.outbound.missed(count);
        }
    }

    /// Resolves once the last announced client has gone; a client that never
    /// announced (`status`, a version probe) neither triggers nor holds it.
    pub async fn wait_unattended(&self) {
        self.unattended.notified().await;
    }

    pub fn is_unattended(&self) -> bool {
        no_announced(&self.lock())
    }

    pub fn subscribe_attended(&self) -> watch::Receiver<bool> {
        self.attended.subscribe()
    }

    fn note_departure(&self, clients: &HashMap<u64, Conn>, was_announced: bool) {
        if was_announced && no_announced(clients) {
            self.unattended.notify_one();
            self.attended
                .send_if_modified(|attended| std::mem::replace(attended, false));
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Conn>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct Dropped(BTreeMap<&'static str, u64>);

impl Dropped {
    fn add(&mut self, kind: &'static str) {
        *self.0.entry(kind).or_default() += 1;
    }

    fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

impl fmt::Display for Dropped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut kinds: Vec<_> = self.0.iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let total: u64 = self.0.values().sum();
        let each = kinds
            .iter()
            .map(|(kind, n)| format!("{kind} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(f, "{total} runtime event(s): {each}")
    }
}

fn cached(
    slot: &mut Option<Option<String>>,
    encode: impl FnOnce() -> Option<String>,
) -> Option<&str> {
    slot.get_or_insert_with(encode).as_deref()
}

fn connected(clients: &HashMap<u64, Conn>, client: &str) -> bool {
    (clients.values().filter_map(|c| c.announced.as_ref())).any(|a| a.client.client_id == client)
}

fn no_announced(clients: &HashMap<u64, Conn>) -> bool {
    clients.values().all(|o| o.announced.is_none())
}

/// Ends a connection's claim to carry a session's rows in a stream.
pub(crate) struct StreamedRows {
    clients: Clients,
    conn: u64,
    session_id: String,
}

impl Drop for StreamedRows {
    fn drop(&mut self) {
        let mut clients = self.clients.lock();
        let Some(client) = clients.get_mut(&self.conn) else {
            return;
        };
        if let Some(streams) = client.streamed.get_mut(&self.session_id) {
            *streams -= 1;
            if *streams == 0 {
                client.streamed.remove(&self.session_id);
            }
        }
    }
}

fn scope(event: &RuntimeEvent) -> Option<EventScope> {
    let (session_id, collapse) = match event {
        RuntimeEvent::SessionRevised {
            session_id,
            turns,
            author,
            ..
        } => (
            session_id,
            Some(Collapse::Revision {
                author: author.as_ref().map(|a| a.client_id.clone()),
                turns: !turns.is_empty(),
            }),
        ),
        RuntimeEvent::SessionGlance { session_id, .. } => (session_id, Some(Collapse::Glance)),
        RuntimeEvent::SessionLifecycle { session_id, .. }
        | RuntimeEvent::SessionReset { session_id, .. }
        | RuntimeEvent::SessionViewers { session_id, .. }
        | RuntimeEvent::GoalChanged { session_id, .. } => (session_id, None),
        _ => return None,
    };
    Some(EventScope {
        session: session_id.clone(),
        collapse,
    })
}

fn audience(event: &RuntimeEvent) -> Audience {
    match event {
        RuntimeEvent::SessionRevised {
            session_id, turns, ..
        } => Audience::Revision {
            session_id: session_id.clone(),
            turns: !turns.is_empty(),
        },
        RuntimeEvent::SessionReset { session_id, .. } => {
            Audience::Watchers("SessionReset", session_id.clone())
        }
        RuntimeEvent::SessionViewers { session_id, .. } => {
            Audience::Watchers("SessionViewers", session_id.clone())
        }
        RuntimeEvent::AccountChanged => Audience::Announced("AccountChanged"),
        RuntimeEvent::GoalChanged { .. } => Audience::Announced("GoalChanged"),
        RuntimeEvent::PtyAgentChanged { .. } => Audience::Announced("PtyAgentChanged"),
        RuntimeEvent::UiRequested {
            request:
                UiRequest::Notify {
                    asking:
                        Some(Asking {
                            driver: Some(driver),
                            ..
                        }),
                    ..
                },
        } => Audience::Driver("UiRequested", driver.clone()),
        RuntimeEvent::UiRequested { .. } => Audience::Announced("UiRequested"),
        RuntimeEvent::WorkstreamsChanged { .. } => Audience::Announced("WorkstreamsChanged"),
        RuntimeEvent::LeadQueueChanged { .. } => Audience::Announced("LeadQueueChanged"),
        RuntimeEvent::LeadThreadsChanged { .. } => Audience::Announced("LeadThreadsChanged"),
        RuntimeEvent::MergeLineChanged { .. } => Audience::Announced("MergeLineChanged"),
        RuntimeEvent::SessionWorking { .. } => Audience::Announced("SessionWorking"),
        RuntimeEvent::SessionGlance { .. } => Audience::Announced("SessionGlance"),
        RuntimeEvent::WorkstreamArchiving { .. } => Audience::Announced("WorkstreamArchiving"),
        RuntimeEvent::SettingsChanged => Audience::Announced("SettingsChanged"),
        RuntimeEvent::ProjectAddWaiting { .. } => Audience::Announced("ProjectAddWaiting"),
        RuntimeEvent::WorktreeChanged { workstream_id } => {
            Audience::Worktree(workstream_id.clone())
        }
        _ => Audience::Everyone,
    }
}

/// Subscribes once and forwards each event to its audience. `Lagged` is
/// handled here, where the broadcast receiver lives.
pub fn spawn_forwarder(runtime: &HyprlayerRuntime, clients: Clients) -> JoinHandle<()> {
    let mut rx = runtime.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => clients.send_event(event),
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!("event forwarder fell {n} runtime events behind");
                    clients.missed(n);
                }
                Err(RecvError::Closed) => break,
            }
        }
        tracing::info!("runtime event stream closed; no more events reach clients");
    })
}

fn event_kind(event: &hyprlayer_core::models::RuntimeEvent) -> &'static str {
    use hyprlayer_core::models::RuntimeEvent as E;
    match event {
        E::ConfigChanged => "ConfigChanged",
        E::BinariesChanged => "BinariesChanged",
        E::ThoughtsIndexUpdated { .. } => "ThoughtsIndexUpdated",
        E::DocStateChanged { .. } => "DocStateChanged",
        E::ProjectsChanged => "ProjectsChanged",
        E::WorkstreamsChanged { .. } => "WorkstreamsChanged",
        E::LeadQueueChanged { .. } => "LeadQueueChanged",
        E::LeadThreadsChanged { .. } => "LeadThreadsChanged",
        E::MergeLineChanged { .. } => "MergeLineChanged",
        E::PrStatusChanged { .. } => "PrStatusChanged",
        E::WorktreeChanged { .. } => "WorktreeChanged",
        E::ReviewChanged { .. } => "ReviewChanged",
        E::WorkstreamBranchChanged { .. } => "WorkstreamBranchChanged",
        E::SessionLifecycle { .. } => "SessionLifecycle",
        E::SessionRevised { .. } => "SessionRevised",
        E::SessionReset { .. } => "SessionReset",
        E::SessionViewers { .. } => "SessionViewers",
        E::SessionWorking { .. } => "SessionWorking",
        E::SessionGlance { .. } => "SessionGlance",
        E::WorkstreamArchiving { .. } => "WorkstreamArchiving",
        E::SettingsChanged => "SettingsChanged",
        E::ScriptRunChanged { .. } => "ScriptRunChanged",
        E::ProjectCreateProgress { .. } => "ProjectCreateProgress",
        E::ProjectAddWaiting { .. } => "ProjectAddWaiting",
        E::AccountChanged => "AccountChanged",
        E::GoalChanged { .. } => "GoalChanged",
        E::PtyAgentChanged { .. } => "PtyAgentChanged",
        E::UiRequested { .. } => "UiRequested",
    }
}
