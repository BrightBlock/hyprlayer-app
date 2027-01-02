//! A GPUI entity per open session: it reads the log, attaches the session stream, feeds every
//! item to the store and runs the effects the store returns on the io thread. `Watch` sends
//! `watch_sessions` for every open session at once, since the server replaces the set.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use gpui::{Context, Entity, EventEmitter, Subscription, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::replay::snapshot;
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::models::{ClientRef, LeadCodexSignIn, LogCursor, Session, SessionTurns};
use hyprlayer_core::{Harness, PermissionMode, SessionState};
use hyprlayer_models::{RewindReach, SessionContext};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{SessionEvents, SessionFrame};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use super::drafts;
use super::kept::Kept;
use super::question::QuestionDraft;
use super::store::{
    self, Attached, AuthWatch, Fetched, Logins, Meta, Outgoing, QueuedMessage, Read, ReadFor, Revs,
    SessionEntry, Undo, Unsent,
};
use super::sync::SyncPhase;
use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::io::Io;
use crate::navigation::SignIns;
use crate::navigation::toast::Tone;

mod actions;
mod effects;
mod frames;
mod pagination;
mod watch;

use watch::Viewers;
pub use watch::Watch;

pub(super) const SYNCED_FLASH: Duration = Duration::from_secs(3);
/// How often a showing sign-in card checks whether the harness is signed in again.
pub(super) const AUTH_POLL: Duration = Duration::from_secs(5);
/// Cap on queued stream frames coalesced into one UI update before yielding to the event loop.
pub(super) const FRAME_BATCH: usize = 256;

/// Set by a test that runs Stop's check itself (`stop_due`), once it has seen the turn end.
#[cfg(feature = "test-support")]
pub static HOLD_STOP_CHECKS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Set by a test that lands a `watch_sessions` reply late: each reply, read on the server, waits
/// here until the test clears it, and `WATCH_REPLIES_HELD` counts the ones that waited.
#[cfg(feature = "test-support")]
pub static HOLD_WATCH_REPLIES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "test-support")]
pub static WATCH_REPLIES_HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Error codes the next sends fail with, in order, before they reach the server.
#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub static FAIL_SENDS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// A `stale_transcript` refusal names the send's own revision, so there is nothing to pull.
#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub(super) fn refused(base_rev: Option<u64>) -> Option<WireError> {
    if let Some(code) = FAIL_SENDS
        .lock()
        .ok()
        .filter(|codes| !codes.is_empty())
        .map(|mut codes| codes.remove(0))
    {
        let rev = base_rev.unwrap_or_default();
        if code == "stale_transcript_behind" {
            return Some(WireError {
                code: "stale_transcript".into(),
                message: "this session moved on: 1 newer turn(s) from another client".into(),
                remedy: None,
                stale_transcript: Some(hyprlayer_proto::StaleTranscript {
                    rev: rev + 1,
                    committed_rev: rev + 1,
                    missing_turns: 1,
                }),
            });
        }
        return Some(WireError {
            code: code.into(),
            message: "The server refused the message.".into(),
            remedy: None,
            stale_transcript: (code == "stale_transcript").then_some(
                hyprlayer_proto::StaleTranscript {
                    rev,
                    committed_rev: rev,
                    missing_turns: 0,
                },
            ),
        });
    }
    None
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", feature = "test-support")))]
pub(super) fn refused(_: Option<u64>) -> Option<WireError> {
    None
}

/// `SendOutcome`: whether the harness has or will get the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Sent, or queued behind the running turn.
    Taken,
    /// Waiting on the session's resume; `resumed` says how it settled.
    Resuming,
    /// No session to take it.
    Dropped,
}

/// `SendOutcome` once the send RPC answered: how a `send_tracked` call settled.
#[derive(Debug, Clone, PartialEq)]
pub enum Ack {
    Pending,
    Sent,
    /// In the local queue; TS's `"queued"` counts as delivered.
    Queued,
    /// Gone without a refusal: its resume failed, or the session closed.
    Dropped,
    Failed(UiError),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionNotice {
    NeedsYou,
    /// Messages handed back to the composer; `take_returned` collects them.
    Returned,
    LeadHandoff(String),
    /// `onRewind`: `text` becomes the draft, and a rewind to the first message starts the tab over.
    Rewind {
        text: String,
        first: bool,
    },
    Toast {
        title: &'static str,
        body: String,
        tone: Tone,
    },
    /// A send, resume or relaunch the composer made failed; the composer shows it.
    Failed(UiError),
    /// An earlier session failure cleared once the session attached or started a turn.
    ErrorCleared,
    PermissionModeRolledBack {
        rejected: PermissionMode,
        confirmed: Option<PermissionMode>,
    },
}

impl EventEmitter<SessionNotice> for SessionModel {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInAt {
    Unknown,
    Harness,
    Lead,
}

pub(super) struct Stream {
    id: u64,
    client: Arc<RpcClient>,
    pump: JoinHandle<()>,
}

pub(super) struct Opened {
    read: Read,
    /// The server refused a tail read, so this connection reads forward.
    tail_refused: bool,
    live: bool,
    /// The mode the session last asked for, which a relaunch uses.
    requested: Option<PermissionMode>,
}
/// A session stream's answer, its id, its frames and the client it runs on.
pub(super) type Answered<T> = (T, u64, SessionEvents, Arc<RpcClient>);
pub(super) type Attach = Answered<Attached>;

pub(super) type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(super) enum Msg {
    Opened(Result<Opened, WireError>),
    Read(u64, ReadFor, Result<Fetched, WireError>),
    Attached(u64, u8, Result<Attach, WireError>),
    Restarted(u64, Option<QueuedMessage>, Result<Attach, WireError>),
    LeadRetried(u64, Result<String, WireError>),
    /// The user turn rewound to, and whether the harness's own memory was cut too.
    Rewound(u32, Result<Answered<RewindReach>, WireError>),
    Frame(u64, SessionFrame),
    /// The stream ended with no `Exited`: the connection dropped.
    Ended(u64),
    Page(Result<SessionTurns, WireError>),
    Sent(Outgoing, Result<Option<String>, WireError>),
    PermissionModeSet {
        mode: PermissionMode,
        result: Result<(), WireError>,
    },
    /// The toast title a failed answer shows.
    Answered(Undo, &'static str, Result<(), WireError>),
    Cancelled(String, Option<bool>),
    Withdrawn(Vec<String>),
    StopDue(f64),
    Reload(Result<bool, WireError>),
    Reattach(Result<bool, WireError>),
    /// Whether the server runs a session that turned working while this tab was detached.
    Followed(Result<bool, WireError>),
    RetryDue(u64),
    Unflash(String),
    AuthChecked(u64, Result<Logins, WireError>),
    SignInPlaced(u64, Result<LeadCodexSignIn, WireError>),
    AuthDue(u64),
    ContextRead(u64, Result<Option<SessionContext>, WireError>),
}

/// A live stream already opened by `StartStageSession`, handed directly to `SessionModel` so it
/// does not cancel the stream and re-open a second `ResumeSession` stream.
pub struct PreOpenedStream {
    pub client: Arc<RpcClient>,
    pub stream_id: u64,
    pub events: SessionEvents,
    pub harness: Harness,
    pub permission_mode: Option<PermissionMode>,
}

pub struct SessionModel {
    id: String,
    /// A Lead's send may go to a successor on another engine.
    lead: bool,
    meta: Option<Meta>,
    entry: Option<SessionEntry>,
    connection: Entity<Connection>,
    io: Io,
    watch: Entity<Watch>,
    self_id: String,
    viewers: Viewers,
    contexts_heard: u64,
    /// Bumped per attach and detach; frames from an older stream are dropped.
    epoch: u64,
    stream: Option<Stream>,
    pre_opened: Option<PreOpenedStream>,
    /// Only the latest paced retry fires.
    retry: u64,
    auth: AuthWatch,
    /// Only the latest check's result and timer carry the sign-in poll on.
    auth_check: u64,
    auth_polling: bool,
    sign_in_at: SignInAt,
    returned: Vec<QueuedMessage>,
    shown_back: usize,
    // WHY: a crash can leave it both saved here and in the draft.
    returned_on_open: bool,
    /// Where the entry's sends are saved, by `drafts::key`, and what was saved last.
    kept: Entity<Kept>,
    kept_key: String,
    kept_last: Unsent,
    error: Option<UiError>,
    /// False once this connection's server refused a tail read.
    tail_reads: bool,
    /// A detached tab's liveness check for a turn that started elsewhere is in flight.
    following: bool,
    /// When the entry last read as working, for `activeWorkstreamIds`'s grace.
    worked_at: Option<Instant>,
    /// `armResumeAfterSend`: the goal the next composer send resumes.
    armed: Option<String>,
    tickets: u64,
    /// Tickets whose send RPC hasn't answered; an echo can land before the answer does.
    sending: HashSet<u64>,
    /// Tracked sends whose caller reports their failure, so the composer and the tab don't.
    acks: HashMap<u64, Ack>,
    /// Each open ask's answers so far, by request id, shared by every card that shows it.
    question_drafts: HashMap<String, Entity<QuestionDraft>>,
    /// Bumped whenever anything other than an in-place `PartialText` tail append changes.
    structural_rev: u64,
    /// Bumped on every `PartialText`-only batch appending to an already-open tail assistant item.
    stream_rev: u64,
    tx: UnboundedSender<Msg>,
    lane: UnboundedSender<Job>,
    _drain: Task<()>,
    _notices: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameApplied {
    Ignored,
    Stream,
    Structural,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StreamGuard {
    items_len: usize,
    open_assistant: Option<usize>,
    state: SessionState,
    streaming: bool,
    compacting: bool,
    held_len: usize,
    queued_len: usize,
    divider_seq: Option<i64>,
    sync_local_rev: u64,
    sync_remote_rev: u64,
    sync_phase: Option<SyncPhase>,
    sync_pending: usize,
}

impl StreamGuard {
    pub(super) fn of(entry: &SessionEntry) -> Self {
        let sync = entry.sync.as_ref();
        Self {
            items_len: entry.view.items.len(),
            open_assistant: entry.view.open_assistant_index(),
            state: entry.view.state,
            streaming: entry.view.streaming,
            compacting: entry.view.compacting,
            held_len: entry.held.len(),
            queued_len: entry.queued.len(),
            divider_seq: entry.divider.as_ref().map(|d| d.seq),
            sync_local_rev: sync.map_or(0, |s| s.local_rev),
            sync_remote_rev: sync.map_or(0, |s| s.remote_rev),
            sync_phase: sync.map(|s| s.phase),
            sync_pending: sync.map_or(0, |s| s.pending_turns.len()),
        }
    }
}

pub(super) use crate::format::now_ms;

pub(super) fn mint() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

impl SessionModel {
    /// `restoreSessionIfNeeded` for a session row: fold its log, then attach if the server runs it.
    pub fn open(
        session: &Session,
        unsent: Unsent,
        connection: Entity<Connection>,
        io: Io,
        watch: Entity<Watch>,
        kept: Entity<Kept>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::open_with_stream(session, unsent, None, connection, io, watch, kept, cx)
    }

    /// Opens a session model, adopting an already-opened `StartStageSession` stream directly when
    /// provided instead of cancelling and re-opening via `ResumeSession`.
    #[expect(clippy::too_many_arguments)]
    pub fn open_with_stream(
        session: &Session,
        unsent: Unsent,
        pre_opened: Option<PreOpenedStream>,
        connection: Entity<Connection>,
        io: Io,
        watch: Entity<Watch>,
        kept: Entity<Kept>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, mut rx) = unbounded_channel();
        let drain = cx.spawn(async move |this, cx| {
            let mut pending = None;
            loop {
                let Some(first) = (match pending.take() {
                    Some(msg) => Some(msg),
                    None => rx.recv().await,
                }) else {
                    return;
                };
                let updated = this.update(cx, |this, cx| {
                    pending = this.drain_batch(first, &mut rx, cx);
                });
                if updated.is_err() {
                    return;
                }
                if pending.is_some() || !rx.is_empty() {
                    yield_now().await;
                }
            }
        });
        let notices = cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
            this.notice(notice, cx)
        });
        let (lane, mut jobs) = unbounded_channel::<Job>();
        io.handle().spawn(async move {
            while let Some(job) = jobs.recv().await {
                job.await;
            }
        });
        let self_id = connection.read(cx).identity().client_id.clone();
        let kept_key = drafts::key(&connection.read(cx).target().name(), &session.id);
        let mut this = Self {
            id: session.id.clone(),
            lead: session.lead,
            meta: Some(Meta {
                id: session.id.clone(),
                workstream_id: session.workstream_id.clone(),
                stage: session.stage,
                harness: session.harness,
                permission_mode: session.requested_permission_mode,
                unsent: unsent.clone(),
            }),
            entry: None,
            connection,
            io,
            watch,
            self_id,
            viewers: Viewers::default(),
            contexts_heard: 0,
            epoch: 0,
            stream: None,
            pre_opened: None,
            retry: 0,
            auth: AuthWatch::default(),
            auth_check: 0,
            auth_polling: false,
            sign_in_at: SignInAt::Unknown,
            returned: Vec::new(),
            shown_back: 0,
            returned_on_open: false,
            kept,
            kept_key,
            kept_last: unsent,
            error: None,
            tail_reads: true,
            following: false,
            worked_at: None,
            armed: None,
            tickets: 0,
            sending: HashSet::new(),
            acks: HashMap::new(),
            question_drafts: HashMap::new(),
            structural_rev: 0,
            stream_rev: 0,
            tx,
            lane,
            _drain: drain,
            _notices: notices,
        };
        cx.observe_global::<SignIns>(|this, cx| this.signed_in(cx))
            .detach();
        if let Some(pre) = pre_opened {
            let requested = pre.permission_mode;
            let synced = this.synced(cx);
            this.pre_opened = Some(pre);
            let opened = Opened {
                read: Read {
                    entries: Vec::new(),
                    cursor: LogCursor::Empty,
                    revs: synced.then_some(Revs {
                        rev: 0,
                        reset_rev: 0,
                    }),
                    open: None,
                },
                live: true,
                requested,
                tail_refused: false,
            };
            this.opened(Ok(opened), cx);
        } else {
            this.read_open(cx);
        }
        this
    }

    pub fn is_lead(&self) -> bool {
        self.lead
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn structural_rev(&self) -> u64 {
        self.structural_rev
    }

    pub fn stream_rev(&self) -> u64 {
        self.stream_rev
    }

    /// `None` until the first read lands.
    pub fn entry(&self) -> Option<&SessionEntry> {
        self.entry.as_ref()
    }

    pub fn self_id(&self) -> &str {
        &self.self_id
    }

    pub fn viewers(&self) -> &[ClientRef] {
        &self.viewers.list
    }

    pub fn link(&self) -> (Entity<Connection>, Io) {
        (self.connection.clone(), self.io.clone())
    }

    pub fn error(&self) -> Option<&UiError> {
        self.error.as_ref()
    }

    pub fn returned(&mut self, cx: &mut Context<Self>) -> (Vec<QueuedMessage>, bool) {
        self.keep_unsent(cx);
        self.kept.read(cx).flush();
        let new = self.returned[self.shown_back..].to_vec();
        self.shown_back = self.returned.len();
        (new, std::mem::take(&mut self.returned_on_open))
    }

    pub fn holds_returned(&self) -> bool {
        self.shown_back > 0
    }

    pub fn returned_kept(&mut self, cx: &mut Context<Self>) {
        self.returned.drain(..std::mem::take(&mut self.shown_back));
        self.keep_unsent(cx);
    }

    pub fn settled(&self) -> bool {
        self.entry.as_ref().is_some_and(store::settled)
    }

    pub fn unsent(&self) -> Vec<QueuedMessage> {
        let saved = match (&self.entry, &self.meta) {
            (Some(entry), _) => store::unsent(entry),
            (None, Some(meta)) => meta.unsent.clone(),
            (None, None) => Unsent::default(),
        };
        (self.returned[self.shown_back..].iter().cloned())
            .chain(saved.returned)
            .chain(saved.unechoed)
            .chain(saved.queued.into_iter().filter(|m| !m.cancelling))
            .collect()
    }

    pub fn forget_unsent(&mut self, cx: &mut Context<Self>) {
        self.returned.clear();
        self.shown_back = 0;
        if let Some(entry) = &mut self.entry {
            entry.queued.clear();
            entry.unechoed.clear();
            entry.deferred.clear();
        }
        if let Some(meta) = &mut self.meta {
            meta.unsent = Unsent::default();
        }
        self.kept_last = Unsent::default();
        let key = self.kept_key.clone();
        self.kept.update(cx, |k, _| k.set(&key, Unsent::default()));
    }

    pub fn is_auto_allowed(&self, tool_name: &str) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| store::is_auto_allowed(e, tool_name))
    }

    /// What the drive bridge and the E2E read: the view's status, its items as `replay::snapshot`
    /// hashes, and the sends and asks still open.
    pub fn dump(&self) -> Value {
        let Some(entry) = &self.entry else {
            return json!({ "id": self.id, "state": null, "error": self.error.as_ref().map(|e| &e.message) });
        };
        let view = &entry.view;
        json!({
            "id": self.id,
            "state": view.state.as_str(),
            "streaming": view.streaming,
            "live": entry.live,
            "link": entry.link,
            "phase": entry.sync.as_ref().map_or(SyncPhase::InSync, |s| s.phase),
            "appliedSeq": entry.applied_seq,
            "permissionMode": entry.permission_mode,
            "planning": entry.planning,
            "items": snapshot(view).items,
            "kinds": view.items.iter().map(kind).collect::<Vec<_>>(),
            "queued": entry.queued,
            "returned": self.returned,
            "pendingPermission": view.pending_permission,
            "pendingQuestion": view.pending_question,
            "authSeen": self.auth.seen(),
            "viewers": self.viewers.list.iter().map(|v| &v.client_id).collect::<Vec<_>>(),
            "error": self.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Drop for SessionModel {
    fn drop(&mut self) {
        self.detach();
    }
}

/// An item's kind, as the placeholder list and the dump name it.
pub fn kind(item: &TranscriptItem) -> &'static str {
    match item.kind {
        ItemKind::User { .. } => "user",
        ItemKind::Assistant { .. } => "assistant",
        ItemKind::Thinking { .. } => "thinking",
        ItemKind::Skill { .. } => "skill",
        ItemKind::Tool { .. } => "tool",
        ItemKind::Permission { .. } => "permission",
        ItemKind::Error { .. } => "error",
        ItemKind::Compact { .. } => "compact",
        ItemKind::Received { .. } => "received",
        ItemKind::MessageHeld { .. } => "messageHeld",
        ItemKind::Wakeup { .. } => "wakeup",
        ItemKind::TaskUpdate { .. } => "taskUpdate",
        ItemKind::NativeContinuation { .. } => "nativeContinuation",
        ItemKind::Relaunched { .. } => "relaunched",
        ItemKind::Rewound => "rewound",
        ItemKind::Exit { .. } => "exit",
        ItemKind::Interrupted { .. } => "interrupted",
    }
}
