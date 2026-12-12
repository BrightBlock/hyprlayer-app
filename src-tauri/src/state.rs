use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use hyprlayer_core::CoreError;
use hyprlayer_proto::WireError;

use crate::client::RpcClient;
use crate::commands::hosts::{ConnectionState, ConnectionStatus};
use crate::error::{AppError, CmdResult};
use crate::hosts::Target;

struct Connection {
    client: Option<Arc<RpcClient>>,
    /// The server `hosts.json` named when this connection was opened
    /// (ADR-0009, plan Phase 5).
    target: Target,
    failure: Option<AppError>,
    /// Set only by `mark_lost()`. Distinguishes "never connected this
    /// launch" (`Failed`) from "was connected and the stream ended"
    /// (`Lost`) — both leave `client: None`, but only `Lost` can promise
    /// sessions and terminals are still running on the far side.
    lost: bool,
    outdated: bool,
    /// The server answered `announce_client` with transcript sync.
    transcript_sync: bool,
}

pub struct AppState {
    connection: RwLock<Connection>,
    streams: Arc<ChannelStreams>,
}

/// Server streams pumped into Tauri channels, keyed by channel id, so the webview can end one it stopped reading.
#[derive(Default)]
pub struct ChannelStreams(Mutex<OpenStreams>);

#[derive(Default)]
struct OpenStreams {
    open: HashMap<u32, OpenStream>,
    // A release can land before the command that opened its stream registers the pump.
    early: VecDeque<u32>,
}

struct OpenStream {
    stream_id: u64,
    // Stream ids are per connection, so the cancel goes to the one that opened it.
    client: Arc<RpcClient>,
    task: tauri::async_runtime::JoinHandle<()>,
}

const EARLY_RELEASE_CAP: usize = 256;

impl ChannelStreams {
    pub fn spawn<F>(
        self: &Arc<Self>,
        channel_id: u32,
        client: Arc<RpcClient>,
        stream_id: u64,
        pump: F,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut guard = self.lock();
        if let Some(i) = guard.early.iter().position(|&id| id == channel_id) {
            guard.early.remove(i);
            drop(guard);
            cancel(client, stream_id);
            return;
        }
        let streams = Arc::clone(self);
        let task = tauri::async_runtime::spawn(async move {
            pump.await;
            streams.finished(channel_id, stream_id);
        });
        guard.open.insert(
            channel_id,
            OpenStream {
                stream_id,
                client,
                task,
            },
        );
    }

    pub fn release(&self, channel_ids: &[u32]) {
        let mut ended = Vec::new();
        {
            let mut guard = self.lock();
            for id in channel_ids {
                match guard.open.remove(id) {
                    Some(stream) => ended.push(stream),
                    None => {
                        guard.early.push_back(*id);
                        if guard.early.len() > EARLY_RELEASE_CAP {
                            guard.early.pop_front();
                        }
                    }
                }
            }
        }
        for stream in ended {
            stream.task.abort();
            cancel(stream.client, stream.stream_id);
        }
    }

    pub async fn ack_frame(&self, channel_id: u32, seq: u64) -> Result<(), WireError> {
        let stream = self
            .lock()
            .open
            .get(&channel_id)
            .map(|s| (s.client.clone(), s.stream_id));
        // A frame drawn after its channel closed has nothing left to pace.
        let Some((client, stream_id)) = stream else {
            return Ok(());
        };
        // Only a server whose hello lists the feature sends frames, and so seqs to ack.
        // server-compat: gated on screen_frames
        client.terminal_frame_ack(stream_id, seq).await
    }

    fn finished(&self, channel_id: u32, stream_id: u64) {
        let mut guard = self.lock();
        if guard
            .open
            .get(&channel_id)
            .is_some_and(|s| s.stream_id == stream_id)
        {
            guard.open.remove(&channel_id);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OpenStreams> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// A gone connection fails the send, which is fine: its streams died with it.
fn cancel(client: Arc<RpcClient>, stream_id: u64) {
    tauri::async_runtime::spawn(async move {
        let _ = client.cancel_stream(stream_id).await;
    });
}

impl AppState {
    pub fn new(client: Arc<RpcClient>, target: Target, outdated: bool) -> Self {
        Self {
            connection: RwLock::new(Connection {
                client: Some(client),
                target,
                failure: None,
                lost: false,
                outdated,
                transcript_sync: false,
            }),
            streams: Arc::default(),
        }
    }

    /// A connection that never established this launch (`setup()`'s
    /// `Outcome::Blocked` path, plan Phase 1 §5): no client, a named reason.
    pub fn failed(target: Target, error: AppError) -> Self {
        Self {
            connection: RwLock::new(Connection {
                client: None,
                target,
                failure: Some(error),
                lost: false,
                outdated: false,
                transcript_sync: false,
            }),
            streams: Arc::default(),
        }
    }

    pub fn streams(&self) -> &Arc<ChannelStreams> {
        &self.streams
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Connection> {
        self.connection
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The live client, or a clone of the stored failure — so every command
    /// answers with the *actual* named reason rather than a generic one.
    pub fn client(&self) -> CmdResult<Arc<RpcClient>> {
        let guard = self.read();
        match &guard.client {
            Some(client) => Ok(client.clone()),
            None => Err(guard
                .failure
                .clone()
                .unwrap_or_else(|| AppError::from(WireError::disconnected()))),
        }
    }

    /// Read by `reconnect_server` to refuse a server that changed under it
    /// (plan Phase 8 §4).
    pub fn target(&self) -> Target {
        self.read().target.clone()
    }

    /// `Some` when connected to a remote host, for a command whose action
    /// only makes sense against the machine the desktop itself is running on
    /// (editor launching, revealing a file, a client-supplied import path).
    pub fn remote_unsupported(&self, action: &str) -> Option<AppError> {
        match &self.read().target {
            Target::Remote(host) => Some(AppError::from(CoreError::RemoteUnsupported {
                action: action.to_string(),
                host: host.label.clone(),
            })),
            Target::Own | Target::LocalProfile(_) => None,
        }
    }

    /// The level read: what the frontend polls to know whether it can trust
    /// the client it has.
    pub fn status(&self) -> ConnectionStatus {
        let guard = self.read();
        let state = if guard.client.is_some() {
            ConnectionState::Connected
        } else if guard.lost {
            ConnectionState::Lost
        } else {
            ConnectionState::Failed
        };
        let (host, local_server_name) = match &guard.target {
            Target::Own => (None, None),
            Target::LocalProfile(_) => (None, Some(guard.target.name())),
            Target::Remote(host) => (Some(host.clone()), None),
        };
        ConnectionStatus {
            state,
            host,
            local_server_name,
            server_version: guard.client.as_ref().map(|c| c.server_version()),
            server_release: guard
                .client
                .as_ref()
                .and_then(|c| c.server_semver().map(str::to_string)),
            server_outdated: guard.client.is_some() && guard.outdated,
            transcript_sync: guard.client.is_some() && guard.transcript_sync,
            error: guard.failure.clone(),
        }
    }

    pub fn transcript_sync(&self) -> bool {
        self.read().transcript_sync
    }

    /// Only for the live client, as `mark_lost`: a retired one's announce must not stick.
    pub fn set_transcript_sync(&self, client: &Arc<RpcClient>, on: bool) {
        let mut guard = self
            .connection
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .client
            .as_ref()
            .is_some_and(|live| Arc::ptr_eq(live, client))
        {
            guard.transcript_sync = on;
        }
    }

    /// The stream ended: drop the client and record `server_disconnected`, so
    /// `status()` reports `Lost` — the state that can still promise sessions
    /// are running on the far side.
    ///
    /// Only the bridge for the *live* client may say so, which is why it hands
    /// its own back: a reconnect's predecessor retires after the swap (plan
    /// Phase 8 §2), and letting it mark the new connection lost would strand a
    /// working client behind a `Lost` status. `false` means it was stale.
    pub fn mark_lost(&self, client: &Arc<RpcClient>) -> bool {
        let mut guard = self
            .connection
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard
            .client
            .as_ref()
            .is_some_and(|live| Arc::ptr_eq(live, client))
        {
            return false;
        }
        guard.client = None;
        guard.failure = Some(AppError::from(WireError::disconnected()));
        guard.lost = true;
        true
    }

    /// A fresh client for the same host (plan Phase 8 §1). Clearing `failure`
    /// and `lost` is what puts `status()` back on `Connected`.
    pub fn reconnected(&self, client: Arc<RpcClient>, outdated: bool) {
        let mut guard = self
            .connection
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.client = Some(client);
        guard.outdated = outdated;
        // Until this client announces.
        guard.transcript_sync = false;
        guard.failure = None;
        guard.lost = false;
    }

    /// A retry failed before this launch ever connected: its reason is newer
    /// than the launch's. `Lost` keeps `server_disconnected`, what it can promise.
    pub fn refailed(&self, error: AppError) {
        let mut guard = self
            .connection
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.client.is_none() && !guard.lost {
            guard.failure = Some(error);
        }
    }

    /// The handshake passed but the connection turned out unusable before it
    /// was ever handed to a command — `setup()`'s second exit, downgraded
    /// (plan Phase 1 §5). `Failed`, not `Lost`: this build never had a
    /// working connection to promise anything from.
    pub fn mark_failed(&self, error: AppError) {
        let mut guard = self
            .connection
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.client = None;
        guard.failure = Some(error);
        guard.lost = false;
    }
}
