//! A GPUI entity per open session: it reads the log, attaches the session stream, feeds every
//! item to the store and runs the effects the store returns on the io thread. `Watch` sends
//! `watch_sessions` for every open session at once, since the server replaces the set.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{Context, Entity, EventEmitter, Subscription, Task, WeakEntity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::replay::snapshot;
use hyprlayer_client::session::transcript::{is_terminal, Attachment, ItemKind, TranscriptItem};
use hyprlayer_core::models::{
    ClientRef, LogCursor, QuestionAnswers, Session, SessionRev, SessionTurns,
};
use hyprlayer_core::{Harness, PermissionMode, RuntimeEvent, SessionEvent, SessionState};
use hyprlayer_models::ThoughtsIndexUpdateKind;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WatchedSession;
use hyprlayer_server::streams::{SessionEvents, SessionFrame, StreamRequest, StreamResponse};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use super::drafts;
use super::kept::Kept;
use super::store::{
    self, Attached, AuthWatch, Ctx, Effect, Fetched, Fold, Link, Logins, Meta, Outgoing,
    QueuedMessage, Read, ReadFor, Relaunch, Revs, SessionEntry, Undo, Unsent,
};
use super::sync::SyncPhase;
use super::written;
use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::features::settings::reauth::SignIns;
use crate::features::settings::HarnessTab;
use crate::io::Io;
use crate::navigation::toast::Tone;

const FOLD_PAGE: u32 = 2000;
const PULL_PAGE: u32 = 200;
const FOLD_RESTARTS: usize = 3;
const SYNCED_FLASH: Duration = Duration::from_secs(3);
/// How often a showing sign-in card checks whether the harness is signed in again.
const AUTH_POLL: Duration = Duration::from_secs(5);
/// Cap on queued stream frames coalesced into one UI update before yielding to the event loop.
const FRAME_BATCH: usize = 256;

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
fn refused(base_rev: Option<u64>) -> Option<WireError> {
    if let Some(code) = FAIL_SENDS
        .lock()
        .ok()
        .filter(|codes| !codes.is_empty())
        .map(|mut codes| codes.remove(0))
    {
        let rev = base_rev.unwrap_or_default();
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
fn refused(_: Option<u64>) -> Option<WireError> {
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
}

impl EventEmitter<SessionNotice> for SessionModel {}

struct Stream {
    id: u64,
    client: Arc<RpcClient>,
    pump: JoinHandle<()>,
}

struct Opened {
    read: Read,
    /// The server refused a tail read, so this connection reads forward.
    tail_refused: bool,
    live: bool,
    /// The mode the session last asked for, which a relaunch uses.
    requested: Option<PermissionMode>,
}
/// A session stream's answer, its id, its frames and the client it runs on.
type Answered<T> = (T, u64, SessionEvents, Arc<RpcClient>);
type Attach = Answered<Attached>;

enum Msg {
    Opened(Result<Opened, WireError>),
    Read(ReadFor, Result<Fetched, WireError>),
    Attached(u8, Result<Attach, WireError>),
    Restarted(Option<QueuedMessage>, Result<Attach, WireError>),
    /// The user turn rewound to, and whether the harness's own memory was cut too.
    Rewound(u32, Result<Answered<bool>, WireError>),
    Frame(u64, SessionFrame),
    /// The stream ended with no `Exited`: the connection dropped.
    Ended(u64),
    Page(Result<SessionTurns, WireError>),
    Sent(Outgoing, Result<Option<String>, WireError>),
    /// The toast title a failed answer shows.
    Answered(Undo, &'static str, Result<(), WireError>),
    Cancelled(String, bool),
    Withdrawn(Vec<String>),
    StopDue,
    Reload(Result<bool, WireError>),
    Reattach(Result<bool, WireError>),
    /// Whether the server runs a session that turned working while this tab was detached.
    Followed(Result<bool, WireError>),
    RetryDue(u64),
    Unflash(String),
    AuthChecked(u64, Result<Logins, WireError>),
    AuthDue(u64),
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
    returned: Vec<QueuedMessage>,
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
    /// Bumped whenever anything other than an in-place `PartialText` tail append changes.
    structural_rev: u64,
    /// Bumped on every `PartialText`-only batch appending to an already-open tail assistant item.
    stream_rev: u64,
    tx: UnboundedSender<Msg>,
    _drain: Task<()>,
    _notices: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameApplied {
    Ignored,
    Stream,
    Structural,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StreamGuard {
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
    fn of(entry: &SessionEntry) -> Self {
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

fn frame_event(frame: &SessionFrame) -> &SessionEvent {
    match frame {
        SessionFrame::Bare(event) => event,
        SessionFrame::Item(item) => &item.event,
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn mint() -> String {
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
    #[allow(clippy::too_many_arguments)]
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
        let self_id = connection.read(cx).identity().client_id.clone();
        let kept_key = drafts::key(&connection.read(cx).target().name(), &session.id);
        let mut this = Self {
            id: session.id.clone(),
            lead: session.lead,
            meta: Some(Meta {
                id: session.id.clone(),
                workstream_id: session.workstream_id.clone(),
                stage: session.stage,
                permission_mode: session.requested_permission_mode,
                unsent: unsent.clone(),
            }),
            entry: None,
            connection,
            io,
            watch,
            self_id,
            viewers: Viewers::default(),
            epoch: 0,
            stream: None,
            pre_opened: None,
            retry: 0,
            auth: AuthWatch::default(),
            auth_check: 0,
            auth_polling: false,
            returned: Vec::new(),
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
            structural_rev: 0,
            stream_rev: 0,
            tx,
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

    fn signed_in(&mut self, cx: &mut Context<Self>) {
        let latest = cx.global::<SignIns>().latest;
        if self.auth_card().map(HarnessTab::from) == latest && latest.is_some() {
            self.retry_auth(cx);
        }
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

    #[cfg(test)]
    pub(crate) fn for_test(
        entry: SessionEntry,
        connection: Entity<Connection>,
        io: Io,
        watch: Entity<Watch>,
        kept: Entity<Kept>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, _rx) = unbounded_channel();
        let self_id = connection.read(cx).identity().client_id.clone();
        let kept_key = drafts::key(&connection.read(cx).target().name(), &entry.id);
        let notices = cx.subscribe(&connection, |_, _, _: &Notice, _| {});
        Self {
            id: entry.id.clone(),
            lead: false,
            meta: None,
            entry: Some(entry),
            connection,
            io,
            watch,
            self_id,
            viewers: Viewers::default(),
            epoch: 1,
            stream: None,
            pre_opened: None,
            retry: 0,
            auth: AuthWatch::default(),
            auth_check: 0,
            auth_polling: false,
            returned: Vec::new(),
            kept,
            kept_key,
            kept_last: Unsent::default(),
            error: None,
            tail_reads: true,
            following: false,
            worked_at: None,
            armed: None,
            tickets: 0,
            sending: HashSet::new(),
            acks: HashMap::new(),
            structural_rev: 0,
            stream_rev: 0,
            tx,
            _drain: Task::ready(()),
            _notices: notices,
        }
    }

    #[cfg(test)]
    pub(crate) fn drain_frames_for_test(
        &mut self,
        frames: Vec<SessionFrame>,
        cx: &mut Context<Self>,
    ) {
        let mut iter = frames.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let (tx, mut rx) = unbounded_channel();
        for frame in iter {
            let _ = tx.send(Msg::Frame(self.epoch, frame));
        }
        let leftover = self.drain_batch(Msg::Frame(self.epoch, first), &mut rx, cx);
        assert!(leftover.is_none());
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

    pub fn error(&self) -> Option<&UiError> {
        self.error.as_ref()
    }

    pub fn take_returned(&mut self) -> Vec<QueuedMessage> {
        std::mem::take(&mut self.returned)
    }

    pub fn is_auto_allowed(&self, tool_name: &str) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| store::is_auto_allowed(e, tool_name))
    }

    pub fn send_message(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        prompt_name: Option<String>,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> Delivery {
        let message = QueuedMessage::new(text, attachments, prompt_name);
        self.send_queued(message, steer, cx)
    }

    fn send_queued(
        &mut self,
        message: QueuedMessage,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> Delivery {
        if self.entry.is_none() {
            return Delivery::Dropped;
        }
        self.step(cx, |e, ctx| store::send_message(e, message, steer, ctx));
        match self.resumed() {
            Some(_) => Delivery::Taken,
            None => Delivery::Resuming,
        }
    }

    fn ticket(&mut self) -> u64 {
        self.tickets += 1;
        self.tickets
    }

    /// `await sendMessage`: `take_ack` reads how it settled. `None` with no entry to take it.
    pub fn send_tracked(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.entry.as_ref()?;
        let ticket = self.ticket();
        self.acks.insert(ticket, Ack::Pending);
        let message = QueuedMessage {
            ticket: Some(ticket),
            ..QueuedMessage::new(text, Vec::new(), prompt_name)
        };
        self.send_queued(message, false, cx);
        Some(ticket)
    }

    /// A settled ack is handed over once; an unknown ticket reads as dropped.
    pub fn take_ack(&mut self, ticket: u64) -> Ack {
        match self.acks.get(&ticket) {
            Some(Ack::Pending) => Ack::Pending,
            _ => self.acks.remove(&ticket).unwrap_or(Ack::Dropped),
        }
    }

    fn settle_acks(&mut self) {
        let Some(entry) = &self.entry else {
            return;
        };
        self.acks
            .iter_mut()
            .filter(|(ticket, ack)| **ack == Ack::Pending && !self.sending.contains(ticket))
            .for_each(|(ticket, ack)| match store::held(entry, *ticket) {
                Some(store::Held::Pending) => {}
                Some(store::Held::Queued) => *ack = Ack::Queued,
                None => *ack = Ack::Dropped,
            });
    }

    pub fn arm_resume(&mut self, goal: String) {
        self.armed = Some(goal);
    }

    /// `handleSend`'s `takeArmedResume`: the reply carries the armed goal, resumed once its send
    /// lands (so the goal's boundary waits for the reply's turn), even after a requeue. One
    /// queued behind the running turn resumes at once.
    pub fn send_armed(
        &mut self,
        text: String,
        attachments: Vec<Attachment>,
        prompt_name: Option<String>,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> Delivery {
        let ticket = self.ticket();
        let message = QueuedMessage {
            ticket: Some(ticket),
            resume: self.armed.take(),
            ..QueuedMessage::new(text, attachments, prompt_name)
        };
        // `takeArmedResume` skips a dropped send, so the goal stays armed.
        if self.entry.is_none() {
            self.armed = message.resume;
            return Delivery::Dropped;
        }
        let delivery = self.send_queued(message, steer, cx);
        let queued = self
            .entry
            .as_mut()
            .and_then(|e| store::take_queued_resume(e, ticket));
        if let Some(goal) = queued {
            self.resume(goal, cx);
        }
        delivery
    }

    fn resume(&self, goal: String, cx: &Context<Self>) {
        self.fire(cx, |client| async move {
            if let Err(e) = client.resume_goal(goal).await {
                log::warn!("resuming the goal after a reply failed: {}", e.message);
            }
        });
    }

    /// How a `Delivery::Resuming` send settled: `None` while its resume runs, `Some(false)` once
    /// a failed resume handed it back.
    pub fn resumed(&self) -> Option<bool> {
        let entry = self.entry.as_ref()?;
        let waiting = entry
            .deferred
            .iter()
            .any(|d| d.until == store::Until::Resumed);
        (!waiting).then_some(entry.link == Link::Attached)
    }

    pub fn steer_queued(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::steer_queued);
    }

    pub fn cancel_queued(&mut self, index: usize, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::cancel_queued_message(e, index));
    }

    /// `setDivider(sid, null)`: a send has read past the other device's turns.
    pub fn clear_divider(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry.as_mut().filter(|e| e.divider.is_some()) {
            entry.divider = None;
            self.structural_rev += 1;
            cx.notify();
        }
    }

    /// Only steps when the draft empties or fills: a step per keystroke rebuilt the transcript.
    pub fn note_composer_input(&mut self, draft: &str, cx: &mut Context<Self>) {
        let drafting = !draft.trim().is_empty();
        let flips = self.entry.as_ref().is_some_and(|e| {
            e.draft != drafting || e.sync.as_ref().is_some_and(|s| s.draft != drafting)
        });
        if flips {
            self.step(cx, |e, ctx| store::note_composer_input(e, draft, ctx));
        }
    }

    pub fn respond_permission(
        &mut self,
        request_id: &str,
        allow: bool,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, ctx| {
            store::respond_permission(e, request_id, allow, message, ctx)
        });
    }

    pub fn allow_for_session(&mut self, request_id: &str, tool_name: &str, cx: &mut Context<Self>) {
        self.step(cx, |e, ctx| {
            store::allow_for_session(e, request_id, tool_name, ctx)
        });
    }

    pub fn answer_question(
        &mut self,
        request_id: &str,
        answers: QuestionAnswers,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, ctx| {
            store::answer_question(e, request_id, answers, ctx)
        });
    }

    pub fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::interrupt_session(e));
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::stop_session);
    }

    /// Stop's escalation check, which `HOLD_STOP_CHECKS` keeps from running on its own.
    #[cfg(feature = "test-support")]
    pub fn stop_due(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::stop_check);
    }

    pub fn kill(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::kill_session);
    }

    pub fn pull_now(&mut self, cx: &mut Context<Self>) {
        self.step(cx, store::pull_now);
    }

    /// The status bar's permission pill.
    pub fn apply_permission_mode(
        &mut self,
        mode: PermissionMode,
        in_place: bool,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, _| store::apply_permission_mode(e, mode, in_place));
    }

    /// The status bar's model picker, for a harness that reads its model only at launch.
    pub fn apply_model(
        &mut self,
        model: String,
        effort: Option<String>,
        mode: Option<PermissionMode>,
        cx: &mut Context<Self>,
    ) {
        self.step(cx, |e, _| store::apply_model(e, model, effort, mode));
    }

    /// `onRewind`. Every page is read before the entry exists, so TS's `rewindRefusal` never applies.
    pub fn rewind(&mut self, item_id: &str, text: &str, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let user_turn = store::user_turn(&entry.view.items, item_id);
        let first = user_turn == 1;
        // A stream already opening would race the rewind's.
        if user_turn == 0 || (!first && entry.link == Link::Resuming) {
            return;
        }
        cx.emit(SessionNotice::Rewind {
            text: text.to_string(),
            first,
        });
        if !first {
            self.step(cx, |e, ctx| store::rewind(e, user_turn, ctx));
        }
    }

    /// The sign-in card's Retry.
    pub fn retry_auth(&mut self, cx: &mut Context<Self>) {
        self.step(cx, |e, _| store::retry_auth(e));
    }

    /// The window came forward: the user may have just signed in elsewhere.
    pub fn check_auth(&mut self, cx: &mut Context<Self>) {
        self.check_logins(cx);
    }

    /// `forgetCard`: the turn settled with no sign-in card left.
    pub fn sign_in_card_closed(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| !store::is_working(&e.view))
            && self.auth_card().is_none()
    }

    fn auth_card(&self) -> Option<Harness> {
        let entry = self.entry.as_ref()?;
        store::open_auth_prompt(&entry.view).and(entry.harness)
    }

    /// Starts the poll when a card shows; it stops itself once none does.
    fn watch_auth(&mut self, cx: &mut Context<Self>) {
        if !self.auth_polling {
            self.check_logins(cx);
        }
    }

    fn check_logins(&mut self, cx: &mut Context<Self>) {
        let Some(harness) = self.auth_card() else {
            return;
        };
        self.auth_polling = true;
        self.auth_check += 1;
        let check = self.auth_check;
        self.rpc(
            cx,
            move |client| async move { logins(&client, harness).await },
            move |result| Msg::AuthChecked(check, result),
        );
    }

    fn auth_checked(
        &mut self,
        check: u64,
        result: Result<Logins, WireError>,
        cx: &mut Context<Self>,
    ) {
        if check != self.auth_check {
            return;
        }
        match result {
            Ok(logins) => {
                let mut watch = std::mem::take(&mut self.auth);
                self.step(cx, |e, _| watch.checked(e, logins));
                self.auth = watch;
            }
            Err(e) => log::warn!("checking {}'s sign-in failed: {}", self.id, e.message),
        }
        if self.auth_card().is_some() {
            self.after(AUTH_POLL, Msg::AuthDue(check));
        } else {
            self.auth_polling = false;
        }
    }

    /// The whole log again, attached anew if the server still runs it (Refresh).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.liveness(Msg::Reload, cx);
    }

    /// `activeWorkstreamIds`: a doc the index updates belongs to a workstream working now or lately.
    fn credited(&self) -> Option<String> {
        const GRACE: Duration = Duration::from_secs(30);
        let entry = self.entry.as_ref()?;
        let recent = self.worked_at.is_some_and(|at| at.elapsed() <= GRACE);
        (store::is_working(&entry.view) || recent).then(|| entry.workstream_id.clone())
    }

    fn apply_step(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionEntry, &Ctx) -> Vec<Effect>,
    ) -> bool {
        let effects = {
            let Some(entry) = self.entry.as_mut() else {
                return false;
            };
            let ctx = Ctx {
                now: now_ms(),
                self_id: Some(&self.self_id),
                mint: &mint,
            };
            f(entry, &ctx)
        };
        self.run(effects, cx);
        true
    }

    fn finish_step(&mut self, cx: &mut Context<Self>) {
        if self
            .entry
            .as_ref()
            .is_some_and(|e| store::is_working(&e.view))
        {
            self.worked_at = Some(Instant::now());
        }
        self.settle_acks();
        self.keep_unsent(cx);
        self.watch_auth(cx);
        cx.notify();
    }

    fn step(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionEntry, &Ctx) -> Vec<Effect>,
    ) {
        if self.apply_step(cx, f) {
            self.structural_rev += 1;
            self.finish_step(cx);
        }
    }

    fn sent(
        &mut self,
        send: Outgoing,
        result: Result<Option<String>, WireError>,
        cx: &mut Context<Self>,
    ) {
        let ticket = send.message.ticket;
        if let Some(t) = ticket {
            self.sending.remove(&t);
        }
        let owned = ticket.filter(|t| self.acks.contains_key(t));
        let handed_back = self
            .entry
            .as_mut()
            .and_then(|entry| entry.send_receipts.remove(&send.client_message_id))
            .unwrap_or(false);
        let error = match result {
            Ok(successor) => {
                self.step(cx, |entry, ctx| {
                    if successor.is_some() {
                        store::forwarded(entry, &send.client_message_id, ctx)
                    } else {
                        store::landed(entry, &send.client_message_id);
                        if handed_back {
                            store::hand_back(
                                entry,
                                &store::HandBack::Declined(send.client_message_id.clone()),
                                true,
                            )
                            .1
                        } else {
                            Vec::new()
                        }
                    }
                });
                if let Some(successor) = successor {
                    cx.emit(SessionNotice::LeadHandoff(successor));
                }
                if let Some(goal) = send.message.resume {
                    self.resume(goal, cx);
                }
                if let Some(ack) = owned.and_then(|t| self.acks.get_mut(&t)) {
                    *ack = Ack::Sent;
                }
                return;
            }
            Err(error) => error,
        };
        let shown = UiError::from(error.clone());
        // The caller toasts its own refusal, as TS's awaited send throws to it.
        self.step(cx, |e, ctx| {
            let effects = store::send_failed(e, send, error, ctx);
            match owned {
                Some(_) => effects
                    .into_iter()
                    .filter(|effect| !matches!(effect, Effect::Failed(_)))
                    .collect(),
                None => effects,
            }
        });
        if let Some(ack) = owned
            .and_then(|t| self.acks.get_mut(&t))
            .filter(|ack| **ack == Ack::Dropped)
        {
            *ack = Ack::Failed(shown);
        }
    }

    /// `keepUnsent`: the saved copy follows every change to the sends the entry holds.
    fn keep_unsent(&mut self, cx: &mut Context<Self>) {
        let Some(unsent) = self.entry.as_ref().map(store::unsent) else {
            return;
        };
        if unsent != self.kept_last {
            self.kept_last = unsent.clone();
            let key = self.kept_key.clone();
            self.kept.update(cx, |k, _| k.set(&key, unsent));
        }
    }

    fn client(&self, cx: &Context<Self>) -> Option<Arc<RpcClient>> {
        self.connection.read(cx).client()
    }

    fn synced(&self, cx: &Context<Self>) -> bool {
        self.connection.read(cx).transcript_sync()
    }

    /// Runs `call` on the io thread and reports through `done`; no client fails it at once.
    fn rpc<T, Fut>(
        &self,
        cx: &Context<Self>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, WireError>) -> Msg + Send + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let tx = self.tx.clone();
        let Some(client) = self.client(cx) else {
            let _ = tx.send(done(Err(WireError::disconnected())));
            return;
        };
        self.io.handle().spawn(async move {
            let _ = tx.send(done(call(client).await));
        });
    }

    /// `rpc` with nothing to report; a call with no client is dropped.
    fn fire<Fut>(&self, cx: &Context<Self>, call: impl FnOnce(Arc<RpcClient>) -> Fut)
    where
        Fut: Future<Output = ()> + Send + 'static,
    {
        if let Some(client) = self.client(cx) {
            self.io.handle().spawn(call(client));
        }
    }

    fn after(&self, delay: Duration, msg: Msg) {
        let tx = self.tx.clone();
        self.io.handle().spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(msg);
        });
    }

    fn read_open(&mut self, cx: &mut Context<Self>) {
        let (id, synced, tail) = (self.id.clone(), self.synced(cx), self.tail_reads);
        self.rpc(
            cx,
            move |client| async move {
                let (opened, active) = tokio::join!(
                    read_open(&client, &id, synced, tail),
                    client.list_active_sessions()
                );
                let (read, tail_refused) = opened?;
                // The server outlives the app (ADR-0009): a session it still runs is attached to.
                let live = active
                    .unwrap_or_else(|e| {
                        log::warn!(
                            "listing live sessions failed; restoring as if none were live: {}",
                            e.message
                        );
                        Vec::new()
                    })
                    .into_iter()
                    .find(|a| a.session.id == id);
                Ok(Opened {
                    read,
                    tail_refused,
                    live: live.is_some(),
                    requested: live.and_then(|a| a.session.requested_permission_mode),
                })
            },
            Msg::Opened,
        );
    }

    fn liveness(&self, done: fn(Result<bool, WireError>) -> Msg, cx: &Context<Self>) {
        let id = self.id.clone();
        self.rpc(
            cx,
            move |client| async move {
                let active = client.list_active_sessions().await?;
                Ok(active.iter().any(|a| a.session.id == id))
            },
            done,
        );
    }

    fn notice(&mut self, notice: &Notice, cx: &mut Context<Self>) {
        match notice {
            // A dropped connection ends every stream without an `Exited`.
            Notice::Connected => {
                self.tail_reads = true;
                if self.entry.is_some() {
                    self.liveness(Msg::Reattach, cx);
                } else if self.meta.is_some() {
                    // The open read failed, or the link dropped under it.
                    self.read_open(cx);
                }
            }
            Notice::Runtime(event) => self.runtime(event, cx),
            Notice::Lost | Notice::EventsMissed => {}
        }
    }

    /// A session resumed by someone else while this tab was detached (a server restart's wake
    /// lands just after the reconnect's own check): attach to it, as that check would have.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let detached = self
            .entry
            .as_ref()
            .is_some_and(|e| e.link == Link::Detached);
        if !detached || self.following {
            return;
        }
        self.following = true;
        self.liveness(Msg::Followed, cx);
    }

    fn runtime(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::SessionRevised {
                session_id,
                rev,
                turns,
                author,
                working,
                ..
            } if *session_id == self.id => {
                self.step(cx, |e, ctx| {
                    store::revised(e, *rev, turns, author.as_ref(), *working, ctx)
                });
                if *working {
                    self.follow(cx);
                }
            }
            RuntimeEvent::SessionReset {
                session_id, rev, ..
            } if *session_id == self.id => self.step(cx, |e, ctx| store::reset(e, *rev, ctx)),
            RuntimeEvent::SessionViewers {
                session_id,
                viewers,
            } if *session_id == self.id => {
                self.viewers.heard(viewers);
                self.structural_rev += 1;
                cx.notify();
            }
            RuntimeEvent::SessionLifecycle {
                session_id, state, ..
            } if *session_id == self.id => {
                if !is_terminal(*state) {
                    self.follow(cx);
                }
                if self.synced(cx) {
                    self.step(cx, |e, ctx| store::lifecycle(e, *state, ctx));
                }
            }
            RuntimeEvent::ThoughtsIndexUpdated { update, ids } => match update {
                ThoughtsIndexUpdateKind::Updated => {
                    if let Some(ws) = self.credited() {
                        written::record(ids, &ws, cx);
                    }
                }
                ThoughtsIndexUpdateKind::Removed => written::forget(ids, cx),
                ThoughtsIndexUpdateKind::Rescanned => {}
            },
            _ => {}
        }
    }

    /// Lifecycle edge observers (`Composer`'s turn clock, `Ready`) transition on: a frame burst
    /// flushes whenever this changes so no turn start, wait or end is coalesced away.
    fn phase_key(&self) -> Option<(SessionState, bool, bool)> {
        self.entry.as_ref().map(|e| {
            (
                e.view.state,
                store::is_busy(&e.view),
                store::is_working(&e.view),
            )
        })
    }

    /// Handles `first`, then drains consecutive queued `Frame`s up to `FRAME_BATCH` while the
    /// lifecycle edge holds, settling acks, unsent persistence and notifications once for the
    /// batch. A batch containing only in-place `PartialText` appends bumps `stream_rev` alone,
    /// letting observers skip structural rebuilds. A peeked non-frame message is returned for the
    /// next update.
    fn drain_batch(
        &mut self,
        first: Msg,
        rx: &mut UnboundedReceiver<Msg>,
        cx: &mut Context<Self>,
    ) -> Option<Msg> {
        let Msg::Frame(epoch, frame) = first else {
            self.handle(first, cx);
            return None;
        };
        let before = self.phase_key();
        let (mut any_stream, mut any_structural) = (false, false);
        let mut record = |res: FrameApplied| match res {
            FrameApplied::Ignored => {}
            FrameApplied::Stream => any_stream = true,
            FrameApplied::Structural => any_structural = true,
        };
        record(self.apply_frame(epoch, frame, cx));
        let mut next_non_frame = None;
        if self.phase_key() == before {
            for _ in 1..FRAME_BATCH {
                let Ok(next) = rx.try_recv() else {
                    break;
                };
                match next {
                    Msg::Frame(epoch, frame) => {
                        record(self.apply_frame(epoch, frame, cx));
                        if self.phase_key() != before {
                            break;
                        }
                    }
                    other => {
                        next_non_frame = Some(other);
                        break;
                    }
                }
            }
        }
        if any_structural {
            self.structural_rev += 1;
            self.finish_step(cx);
        } else if any_stream {
            self.stream_rev += 1;
            if self
                .entry
                .as_ref()
                .is_some_and(|e| store::is_working(&e.view))
            {
                self.worked_at = Some(Instant::now());
            }
            cx.notify();
        }
        next_non_frame
    }

    fn apply_frame(
        &mut self,
        epoch: u64,
        frame: SessionFrame,
        cx: &mut Context<Self>,
    ) -> FrameApplied {
        if epoch != self.epoch {
            return FrameApplied::Ignored;
        }
        let partial = match frame_event(&frame) {
            SessionEvent::PartialText { text, parent_id } => {
                Some(!text.is_empty() && parent_id.as_deref().is_none_or(str::is_empty))
            }
            _ => None,
        };
        let before = self.entry.as_ref().map(StreamGuard::of);
        let effects = {
            let Some(entry) = self.entry.as_mut() else {
                return FrameApplied::Ignored;
            };
            let ctx = Ctx {
                now: now_ms(),
                self_id: Some(&self.self_id),
                mint: &mint,
            };
            store::dispatch(entry, frame, &ctx)
        };
        let effects_empty = effects.is_empty();
        self.run(effects, cx);
        let after = self.entry.as_ref().map(StreamGuard::of);
        match (partial, effects_empty, before) {
            (Some(true), true, Some(b)) if b.open_assistant.is_some() && Some(b) == after => {
                FrameApplied::Stream
            }
            (Some(false), true, Some(b)) if Some(b) == after => FrameApplied::Ignored,
            _ => FrameApplied::Structural,
        }
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Opened(result) => self.opened(result, cx),
            Msg::Read(purpose, Ok(fetched)) => {
                self.step(cx, |e, ctx| store::read_landed(e, purpose, fetched, ctx))
            }
            Msg::Read(purpose, Err(error)) => {
                self.step(cx, |e, ctx| store::read_failed(e, purpose, error, ctx))
            }
            Msg::Attached(_, Ok((attach, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| store::attached(e, attach, replayed, ctx));
            }
            Msg::Attached(attempt, Err(error)) => {
                self.step(cx, |e, ctx| store::attach_failed(e, error, attempt, ctx))
            }
            Msg::Restarted(resend, Ok((attach, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| store::restarted(e, attach, replayed, ctx));
                if let Some(message) = resend {
                    self.step(cx, |e, ctx| store::send_message(e, message, false, ctx));
                }
            }
            // Not attempt 1: a failed restart or rewind leaves the session idle rather than resuming it.
            Msg::Restarted(_, Err(error)) | Msg::Rewound(_, Err(error)) => {
                self.step(cx, |e, ctx| store::attach_failed(e, error, 0, ctx))
            }
            Msg::Rewound(user_turn, Ok((live_rewound, stream_id, mut events, client))) => {
                if self.entry.is_none() {
                    return;
                }
                if !live_rewound {
                    cx.emit(SessionNotice::Toast {
                        title: "Rewound the transcript only",
                        body: "The agent still remembers the removed turns. Its memory couldn't be truncated in place.".into(),
                        tone: Tone::Warn,
                    });
                }
                let (replayed, drained) = received(&mut events);
                self.pump(client, stream_id, events, drained);
                self.step(cx, |e, ctx| {
                    store::rewound(e, user_turn, live_rewound, replayed, ctx)
                });
            }
            Msg::Frame(epoch, frame) if epoch == self.epoch => {
                self.step(cx, |e, ctx| store::dispatch(e, frame, ctx))
            }
            Msg::Ended(epoch) if epoch == self.epoch => {
                log::info!("session {}'s stream ended before it exited", self.id);
                self.stream = None;
                self.step(cx, |e, _| {
                    store::stream_lost(e);
                    Vec::new()
                });
            }
            Msg::Frame(..) | Msg::Ended(_) => {}
            Msg::Page(Ok(page)) => self.step(cx, |e, ctx| store::pull_page(e, page, ctx)),
            Msg::Page(Err(error)) => self.step(cx, |e, ctx| store::pull_failed(e, error, ctx)),
            Msg::Sent(send, result) => self.sent(send, result, cx),
            Msg::Answered(_, _, Ok(())) => {}
            Msg::Answered(undo, title, Err(error)) => {
                cx.emit(SessionNotice::Toast {
                    title,
                    body: error.message.clone(),
                    tone: Tone::Bad,
                });
                self.fail(error);
                self.step(cx, |e, ctx| {
                    store::reopen_ask(e, undo, ctx);
                    Vec::new()
                });
            }
            Msg::Cancelled(id, withdrawn) => self.step(cx, |e, _| {
                store::cancelled(e, &id, withdrawn);
                Vec::new()
            }),
            Msg::Withdrawn(taken) => self.step(cx, |e, ctx| store::withdrawn(e, &taken, ctx)),
            Msg::StopDue => self.step(cx, store::stop_check),
            Msg::Reload(Ok(live)) => self.step(cx, |e, _| store::reload(e, live)),
            Msg::Reload(Err(error)) => self.step(cx, |e, ctx| store::reload_failed(e, error, ctx)),
            Msg::Reattach(Ok(live)) => self.step(cx, |e, _| store::resync(e, live, true)),
            Msg::Followed(result) => {
                self.following = false;
                match result {
                    Ok(true) => self.step(cx, |e, _| store::follow(e)),
                    Ok(false) => {}
                    Err(error) => log::warn!(
                        "checking whether {} runs again failed: {}",
                        self.id,
                        error.message
                    ),
                }
            }
            Msg::Reattach(Err(error)) => {
                log::warn!(
                    "reattaching {} after a reconnect failed: {}",
                    self.id,
                    error.message
                )
            }
            Msg::RetryDue(retry) if retry == self.retry => self.step(cx, store::retry_due),
            Msg::RetryDue(_) => {}
            Msg::Unflash(device) => self.step(cx, |e, _| {
                store::unflash(e, &device);
                Vec::new()
            }),
            Msg::AuthChecked(check, result) => self.auth_checked(check, result, cx),
            Msg::AuthDue(check) if check == self.auth_check => {
                self.auth_polling = false;
                self.watch_auth(cx);
            }
            Msg::AuthDue(_) => {}
        }
    }

    fn opened(&mut self, result: Result<Opened, WireError>, cx: &mut Context<Self>) {
        let Some(mut meta) = self.meta.take() else {
            return;
        };
        let opened = match result {
            Ok(opened) => opened,
            Err(error) => {
                log::error!("restoring {} failed: {}", self.id, error.message);
                self.fail(error);
                self.meta = Some(meta);
                self.structural_rev += 1;
                cx.notify();
                return;
            }
        };
        self.error = None;
        if opened.tail_refused {
            self.tail_reads = false;
        }
        // A pick of the session's own: it relaunches in the mode it last asked for.
        if opened.live {
            meta.permission_mode = opened.requested;
        }
        let ctx = Ctx {
            now: now_ms(),
            self_id: Some(&self.self_id),
            mint: &mint,
        };
        let (entry, effects) = store::restore(meta, &opened.read, opened.live, &ctx);
        self.entry = Some(entry);
        self.watch.update(cx, |w, _| w.schedule());
        self.run(effects, cx);
        self.keep_unsent(cx);
        self.structural_rev += 1;
        cx.notify();
    }

    fn fail(&mut self, error: WireError) {
        log::warn!("session {}: {}: {}", self.id, error.code, error.message);
        self.error = Some(error.into());
    }

    fn run(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            self.run_one(effect, cx);
        }
    }

    fn run_one(&mut self, effect: Effect, cx: &mut Context<Self>) {
        let id = self.id.clone();
        match effect {
            Effect::ReadLog { fold, purpose } => self.read_log(fold, purpose, cx),
            Effect::Attach { attempt } => self.attach(attempt, cx),
            Effect::Restart { relaunch, resend } => self.restart(relaunch, resend, cx),
            Effect::SetPermissionMode(mode) => self.fire(cx, move |client| async move {
                if let Err(e) = client
                    .set_session_permission_mode(id.clone(), Some(mode))
                    .await
                {
                    log::warn!("switching {id}'s mode failed: {}", e.message);
                }
            }),
            Effect::SetModel { model, effort } => self.fire(cx, move |client| async move {
                let wrote = match client.set_session_model(id.clone(), Some(model)).await {
                    Ok(()) => client.set_session_effort(id.clone(), effort).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = wrote {
                    log::warn!("storing {id}'s model failed: {}", e.message);
                }
            }),
            Effect::Rewind { user_turn } => self.rewind_stream(user_turn, cx),
            Effect::Detach => self.detach(),
            Effect::Send(send) => {
                let message = send.message.clone();
                let (cmid, base_rev) = (send.client_message_id.clone(), send.base_rev);
                let refused = refused(base_rev);
                let may_hand_over = self.lead
                    && self
                        .client(cx)
                        .is_some_and(|client| client.server_features().lead_chat_handoff);
                if may_hand_over {
                    if let Some(entry) = self.entry.as_mut() {
                        entry.send_receipts.insert(cmid.clone(), false);
                    }
                }
                if let Some(t) = send.message.ticket {
                    self.sending.insert(t);
                }
                self.rpc(
                    cx,
                    move |client| async move {
                        if let Some(error) = refused {
                            return Err(error);
                        }
                        let docs = message.attachments.into_iter().map(|a| a.path).collect();
                        client
                            .send_desktop_message(
                                id,
                                message.text,
                                docs,
                                message.prompt_name,
                                Some(cmid),
                                base_rev,
                            )
                            .await
                    },
                    move |result| Msg::Sent(send, result),
                );
            }
            Effect::Cancel { client_message_id } => {
                let cmid = client_message_id.clone();
                self.rpc(
                    cx,
                    move |client| async move { client.cancel_queued_message(id, cmid).await },
                    move |result| {
                        let withdrawn = result.unwrap_or_else(|e| {
                            log::warn!("withdrawing a queued message failed: {}", e.message);
                            false
                        });
                        Msg::Cancelled(client_message_id, withdrawn)
                    },
                );
            }
            Effect::Withdraw { client_message_ids } => self.rpc(
                cx,
                move |client| async move {
                    let mut taken = Vec::new();
                    for cmid in client_message_ids {
                        match client.cancel_queued_message(id.clone(), cmid.clone()).await {
                            Ok(true) => taken.push(cmid),
                            Ok(false) => {}
                            Err(e) => {
                                log::warn!("withdrawing a queued message failed: {}", e.message)
                            }
                        }
                    }
                    Ok(taken)
                },
                |result: Result<Vec<String>, WireError>| Msg::Withdrawn(result.unwrap_or_default()),
            ),
            Effect::Respond {
                request_id,
                allow,
                message,
                undo,
            } => self.rpc(
                cx,
                move |client| async move {
                    client
                        .respond_permission(id, request_id, allow, message)
                        .await
                },
                move |result| {
                    let title = if allow {
                        "Allow didn't reach the agent"
                    } else {
                        "Deny didn't reach the agent"
                    };
                    Msg::Answered(undo, title, result)
                },
            ),
            Effect::Answer {
                request_id,
                answers,
                undo,
            } => self.rpc(
                cx,
                move |client| async move { client.answer_question(id, request_id, answers).await },
                move |result| Msg::Answered(undo, "Your answer didn't reach the agent", result),
            ),
            Effect::Interrupt { declines, check } => {
                let tx = self.tx.clone();
                self.fire(cx, move |client| async move {
                    for decline in declines {
                        let declined = match decline {
                            store::Decline::Question(request_id) => {
                                let none = QuestionAnswers::default();
                                client.answer_question(id.clone(), request_id, none).await
                            }
                            store::Decline::Permission(request_id) => {
                                client
                                    .respond_permission(id.clone(), request_id, false, None)
                                    .await
                            }
                        };
                        if let Err(e) = declined {
                            log::warn!("declining {id}'s open prompt failed: {}", e.message);
                        }
                    }
                    if let Err(e) = client.interrupt_session(id.clone()).await {
                        log::warn!("interrupting {id} failed: {}", e.message);
                    }
                    if check {
                        #[cfg(feature = "test-support")]
                        if HOLD_STOP_CHECKS.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        tokio::time::sleep(store::STOP_ESCALATION).await;
                        let _ = tx.send(Msg::StopDue);
                    }
                });
            }
            Effect::Kill { for_stop } => self.fire(cx, move |client| async move {
                let killed = match for_stop && client.server_features().force_stop {
                    // server-compat: gated on force_stop
                    true => client.force_stop_session(id.clone()).await,
                    false => client.kill_session(id.clone()).await,
                };
                if let Err(e) = killed {
                    log::warn!("killing {id} failed: {}", e.message);
                }
            }),
            Effect::ReadPage { cursor } => self.rpc(
                cx,
                move |client| async move { client.list_session_turns(id, cursor, PULL_PAGE).await },
                Msg::Page,
            ),
            Effect::Reload => self.liveness(Msg::Reload, cx),
            Effect::RetryIn(delay) => {
                self.retry += 1;
                self.after(delay, Msg::RetryDue(self.retry));
            }
            Effect::Watch => self.watch.update(cx, |w, _| w.schedule()),
            Effect::FlashSynced { device } => self.after(SYNCED_FLASH, Msg::Unflash(device)),
            Effect::Returned(messages) => {
                // A handed-back reply re-arms its goal for the next composer send only.
                if let Some(goal) = messages.iter().find_map(|m| m.resume.clone()) {
                    self.armed = Some(goal);
                }
                let mine: Vec<_> = messages
                    .into_iter()
                    .filter(|m| !m.ticket.is_some_and(|t| self.acks.contains_key(&t)))
                    .collect();
                if !mine.is_empty() {
                    self.returned.extend(mine);
                    cx.emit(SessionNotice::Returned);
                }
            }
            Effect::Failed(error) => self.fail(error),
            Effect::NeedsYou => cx.emit(SessionNotice::NeedsYou),
        }
    }

    fn read_log(&mut self, fold: Fold, purpose: ReadFor, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let (id, synced) = (self.id.clone(), self.synced(cx));
        let from = entry.sync.as_ref().map(|s| (entry.cursor, s.reset_rev));
        let catch_up = (fold == Fold::CatchUp && synced).then_some(from).flatten();
        self.rpc(
            cx,
            move |client| async move {
                if let Some((cursor, reset_rev)) = catch_up {
                    match read_turns(&client, &id, cursor, Some(reset_rev)).await {
                        Ok(Some(read)) => return Ok(Fetched::Onto(read)),
                        Ok(None) => {}
                        Err(e) if e.code == "session_epoch_advanced" => {}
                        Err(e) => return Err(e),
                    }
                }
                read_whole(&client, &id, synced).await.map(Fetched::Whole)
            },
            move |result| Msg::Read(purpose, result),
        );
    }

    fn attach(&mut self, attempt: u8, cx: &mut Context<Self>) {
        if let Some(pre) = self.pre_opened.take() {
            let attached = Attached {
                harness: pre.harness,
                permission_mode: pre.permission_mode,
                turn_started_at: Some(now_ms()),
            };
            let _ = self.tx.send(Msg::Attached(
                attempt,
                Ok((attached, pre.stream_id, pre.events, pre.client)),
            ));
            return;
        }
        let Some(entry) = &self.entry else {
            return;
        };
        let request = StreamRequest::ResumeSession {
            session_id: self.id.clone(),
            model: None,
            effort: None,
            permission_mode: entry.permission_mode,
            cursor: Some(entry.cursor),
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        let done = move |result| Msg::Attached(attempt, result);
        self.open_stream(request, attached_answer, done, cx);
    }

    fn restart(
        &mut self,
        relaunch: Relaunch,
        resend: Option<QueuedMessage>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = &self.entry else {
            return;
        };
        let request = StreamRequest::RestartSession {
            session_id: self.id.clone(),
            model: relaunch.model,
            effort: relaunch.effort,
            permission_mode: entry.permission_mode,
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        let done = move |result| Msg::Restarted(resend, result);
        self.open_stream(request, attached_answer, done, cx);
    }

    fn rewind_stream(&mut self, user_turn: u32, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else {
            return;
        };
        let request = StreamRequest::RewindSession {
            session_id: self.id.clone(),
            user_turn,
            permission_mode: entry.permission_mode,
            echo_user_messages: true,
            with_meta: self.synced(cx),
            all_partials: false,
        };
        let answer = |response: StreamResponse| match response {
            StreamResponse::RewindSession { live_rewound, .. } => Some(live_rewound),
            _ => None,
        };
        let done = move |result| Msg::Rewound(user_turn, result);
        self.open_stream(request, answer, done, cx);
    }

    fn open_stream<T: Send + 'static>(
        &self,
        request: StreamRequest,
        answer: fn(StreamResponse) -> Option<T>,
        done: impl FnOnce(Result<Answered<T>, WireError>) -> Msg + Send + 'static,
        cx: &Context<Self>,
    ) {
        let command = request.command();
        self.rpc(
            cx,
            move |client| async move {
                let (response, stream_id, events) = client.open_session_stream(request).await?;
                let Some(answered) = answer(response) else {
                    let _ = client.cancel_stream(stream_id).await;
                    return Err(WireError::protocol(format!(
                        "{command} was answered with another command's response"
                    )));
                };
                Ok((answered, stream_id, events, client))
            },
            done,
        );
    }

    fn pump(
        &mut self,
        client: Arc<RpcClient>,
        stream_id: u64,
        mut events: SessionEvents,
        from: Drained,
    ) {
        self.detach();
        let (epoch, tx) = (self.epoch, self.tx.clone());
        let pump = self.io.handle().spawn(async move {
            match from {
                Drained::Exited => return,
                Drained::Ended => {}
                Drained::Waiting => {
                    while let Some(frame) = events.recv().await {
                        let exited = exits(&frame);
                        if tx.send(Msg::Frame(epoch, frame)).is_err() || exited {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Msg::Ended(epoch));
        });
        self.stream = Some(Stream {
            id: stream_id,
            client,
            pump,
        });
    }

    /// Releasing also ends its server stream, which would otherwise run until the session exits.
    fn detach(&mut self) {
        self.epoch += 1;
        if let Some(stream) = self.stream.take() {
            stream.pump.abort();
            self.io.handle().spawn(async move {
                let _ = stream.client.cancel_stream(stream.id).await;
            });
        }
    }

    /// What `watch_sessions` sends for this session.
    fn watched(&self) -> Option<WatchedSession> {
        let entry = self.entry.as_ref()?;
        Some(WatchedSession {
            session_id: self.id.clone(),
            rev: entry.sync.as_ref().map_or(0, |s| s.local_rev),
        })
    }

    // A reply naming a revision or a turn this client hadn't heard of.
    fn stirred(&self, reply: &SessionRev) -> bool {
        let sync = self.entry.as_ref().and_then(|e| e.sync.as_ref());
        let heard = sync.map_or(0, |s| s.local_rev.max(s.remote_rev));
        reply.working
            || reply.in_flight > 0
            || reply.rev > heard
            || reply.reset_rev > sync.map_or(0, |s| s.reset_rev)
    }

    fn polled(&mut self, reply: Option<&SessionRev>, sent: u64, cx: &mut Context<Self>) {
        match reply {
            Some(reply) => {
                self.viewers.polled(&reply.viewers, sent);
                self.step(cx, |e, ctx| store::polled(e, reply, ctx));
            }
            None => self.step(cx, store::gone),
        }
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

/// The logins `harness`'s sign-in check reports.
async fn logins(client: &RpcClient, harness: Harness) -> Result<Logins, WireError> {
    Ok(match harness {
        Harness::Claude => {
            let status = client.claude_auth_status().await?;
            status
                .connected
                .then(|| "claude".to_string())
                .into_iter()
                .collect()
        }
        Harness::Codex => {
            let probe = client.codex_probe().await?;
            probe
                .auth
                .signed_in()
                .then(|| "codex".to_string())
                .into_iter()
                .collect()
        }
        Harness::Opencode => client
            .opencode_auth_list()
            .await?
            .into_iter()
            .filter(|e| e.remedy.is_none())
            .map(|e| e.provider)
            .collect(),
    })
}

/// What a resume or a restart answered.
fn attached_answer(response: StreamResponse) -> Option<Attached> {
    match response {
        StreamResponse::Session {
            session,
            permission_mode,
            turn_started_at,
            ..
        } => Some(Attached {
            harness: session.harness,
            permission_mode,
            turn_started_at,
        }),
        _ => None,
    }
}

/// An exit is a stream's last frame.
fn exits(frame: &SessionFrame) -> bool {
    match frame {
        SessionFrame::Item(item) => matches!(item.event, SessionEvent::Exited { .. }),
        SessionFrame::Bare(event) => matches!(event, SessionEvent::Exited { .. }),
    }
}

/// Where `received` stopped.
enum Drained {
    Waiting,
    Exited,
    Ended,
}

/// The frames already here when the attach is handled, as TS's `bufferedChannel` holds what
/// arrives before the resume answers. One still in flight lands after, as in TS.
fn received(events: &mut SessionEvents) -> (Vec<SessionFrame>, Drained) {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut frames = Vec::new();
    loop {
        // Cancel-safe, so a pending poll loses nothing.
        match std::pin::pin!(events.recv()).poll(&mut cx) {
            Poll::Pending => return (frames, Drained::Waiting),
            Poll::Ready(None) => return (frames, Drained::Ended),
            Poll::Ready(Some(frame)) => {
                let exited = exits(&frame);
                frames.push(frame);
                if exited {
                    return (frames, Drained::Exited);
                }
            }
        }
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
        ItemKind::QueuedCommand { .. } => "queuedCommand",
        ItemKind::TaskUpdate { .. } => "taskUpdate",
        ItemKind::NativeContinuation { .. } => "nativeContinuation",
        ItemKind::Relaunched { .. } => "relaunched",
        ItemKind::Rewound => "rewound",
        ItemKind::Exit { .. } => "exit",
        ItemKind::Interrupted => "interrupted",
    }
}

fn epoch_advanced(error: &WireError) -> bool {
    error.code == "session_epoch_advanced"
}

/// Pages forward from `from`; `None` when `reset_rev` moved off the one held (a rewind between pages).
async fn read_turns(
    client: &RpcClient,
    id: &str,
    from: LogCursor,
    held_reset_rev: Option<u64>,
) -> Result<Option<Read>, WireError> {
    let mut entries = Vec::new();
    let mut cursor = from;
    let mut reset_rev = held_reset_rev;
    loop {
        let page = client
            .list_session_turns(id.to_string(), cursor, FOLD_PAGE)
            .await?;
        if reset_rev.is_some_and(|held| held != page.reset_rev) {
            return Ok(None);
        }
        reset_rev = Some(page.reset_rev);
        entries.extend(page.entries);
        cursor = page.next_cursor;
        if page.remaining == 0 {
            let revs = Revs {
                rev: page.rev,
                reset_rev: page.reset_rev,
            };
            return Ok(Some(Read {
                entries,
                cursor,
                revs: Some(revs),
                open: None,
            }));
        }
    }
}

/// `readLog`: the whole log, forward; with sync it carries the rev it read up to.
async fn read_whole(client: &RpcClient, id: &str, synced: bool) -> Result<Read, WireError> {
    if !synced {
        let entries = client.get_session_log(id.to_string()).await?;
        let cursor = entries
            .last()
            .map_or(LogCursor::Empty, |row| LogCursor::After {
                seq: row.seq,
                created_at: row.created_at,
            });
        return Ok(Read {
            entries,
            cursor,
            revs: None,
            open: None,
        });
    }
    for attempt in 1..=FOLD_RESTARTS {
        match read_turns(client, id, LogCursor::Empty, None).await {
            Ok(Some(read)) => return Ok(read),
            Ok(None) => {}
            Err(e) if attempt < FOLD_RESTARTS && epoch_advanced(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(WireError::internal(format!(
        "{id} kept rewinding while its log was read"
    )))
}

/// The open's read: the tail, then every older page back to the first row, so the live
/// harness's open asks come with it. A server before tail reads is read forward; `true` says so.
async fn read_open(
    client: &RpcClient,
    id: &str,
    synced: bool,
    tail_reads: bool,
) -> Result<(Read, bool), WireError> {
    if !synced || !tail_reads {
        return Ok((read_whole(client, id, synced).await?, false));
    }
    for attempt in 1..=FOLD_RESTARTS {
        match read_back(client, id).await {
            Ok(Some(read)) => return Ok((read, false)),
            Ok(None) => {}
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "unsupported_command" | "unreadable_request"
                ) =>
            {
                return Ok((read_whole(client, id, synced).await?, true));
            }
            Err(e) if attempt < FOLD_RESTARTS && epoch_advanced(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(WireError::internal(format!(
        "{id} kept rewinding while its log was read"
    )))
}

async fn read_back(client: &RpcClient, id: &str) -> Result<Option<Read>, WireError> {
    let tail = client
        .list_session_turns(id.to_string(), LogCursor::Tail, FOLD_PAGE)
        .await?;
    let mut pages = vec![tail.entries];
    let mut next = tail.prev_cursor;
    while let Some(cursor) = next {
        let page = client
            .list_session_turns(id.to_string(), cursor, FOLD_PAGE)
            .await?;
        // A rewind cut the row it reads back from.
        if page.reset_rev != tail.reset_rev {
            return Ok(None);
        }
        next = page.prev_cursor;
        pages.push(page.entries);
    }
    Ok(Some(Read {
        entries: pages.into_iter().rev().flatten().collect(),
        cursor: tail.next_cursor,
        revs: Some(Revs {
            rev: tail.rev,
            reset_rev: tail.reset_rev,
        }),
        open: tail.open_request_ids,
    }))
}

const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_secs(15);
const IDLE_POLL: Duration = Duration::from_secs(60);

enum Timer {
    Schedule,
    Every(Duration),
}

/// Who has the session open. The server reads a `watch_sessions` reply's list before the reply
/// leaves, so a `SessionViewers` heard after the call went out is the newer of the two.
#[derive(Default)]
struct Viewers {
    list: Vec<ClientRef>,
    heard: u64,
}

impl Viewers {
    fn heard(&mut self, list: &[ClientRef]) {
        self.list = list.to_vec();
        self.heard += 1;
    }

    /// Taken as a `watch_sessions` call goes out, and handed back with its reply.
    fn mark(&self) -> u64 {
        self.heard
    }

    /// A reply's list recovers an event this client missed, unless one arrived after the call.
    fn polled(&mut self, list: &[ClientRef], sent: u64) {
        if sent == self.heard {
            self.list = list.to_vec();
        }
    }
}

/// `syncStore`'s watch: one `watch_sessions` per connection for every open session, debounced,
/// then polled; the server counts this client a viewer of each.
pub struct Watch {
    connection: Entity<Connection>,
    io: Io,
    models: Vec<WeakEntity<SessionModel>>,
    /// The server replaces a connection's watched set, so an empty one goes out once to clear it.
    serving: bool,
    every: Duration,
    // Drop `_drain` before `timer` so `ticks` closes on the UI thread before `clock` drops `tick`.
    _drain: Task<()>,
    timer: UnboundedSender<Timer>,
    sends: u64,
    _notices: Subscription,
}

impl Watch {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let (timer, timers) = unbounded_channel();
        let (tick, mut ticks) = unbounded_channel::<()>();
        io.handle().spawn(clock(timers, tick));
        let drain = cx.spawn(async move |this, cx| {
            while ticks.recv().await.is_some() {
                if this.update(cx, |this, cx| this.send(cx)).is_err() {
                    return;
                }
            }
        });
        let notices = cx.subscribe(&connection, |this, _, notice: &Notice, _| match notice {
            // A new connection starts with nothing watched.
            Notice::Connected => {
                this.serving = false;
                this.schedule();
            }
            // A missed `SessionRevised` is read back from the server's rev state.
            Notice::EventsMissed => this.schedule(),
            Notice::Lost | Notice::Runtime(_) => {}
        });
        Self {
            connection,
            io,
            models: Vec::new(),
            serving: false,
            every: POLL,
            _drain: drain,
            timer,
            sends: 0,
            _notices: notices,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let (timer, _timers) = unbounded_channel();
        let notices = cx.subscribe(&connection, |_, _, _: &Notice, _| {});
        Self {
            connection,
            io,
            models: Vec::new(),
            serving: false,
            every: POLL,
            _drain: Task::ready(()),
            timer,
            sends: 0,
            _notices: notices,
        }
    }

    pub fn track(&mut self, model: &Entity<SessionModel>) {
        self.models.retain(|m| m.upgrade().is_some());
        self.models.push(model.downgrade());
        self.schedule();
    }

    pub fn schedule(&mut self) {
        self.every = POLL;
        let _ = self.timer.send(Timer::Schedule);
    }

    /// `watch_sessions` calls sent, for a check that the poll ran.
    pub fn sends(&self) -> u64 {
        self.sends
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        self.models.retain(|m| m.upgrade().is_some());
        let models: Vec<Entity<SessionModel>> =
            self.models.iter().filter_map(WeakEntity::upgrade).collect();
        let (sessions, marks): (Vec<WatchedSession>, Vec<(String, u64)>) = models
            .iter()
            .filter_map(|m| {
                let m = m.read(cx);
                m.watched().map(|w| (w, (m.id.clone(), m.viewers.mark())))
            })
            .unzip();
        let connection = self.connection.read(cx);
        if (sessions.is_empty() && !self.serving) || !connection.transcript_sync() {
            return;
        }
        let Some(client) = connection.client() else {
            return;
        };
        self.sends += 1;
        let watched = !sessions.is_empty();
        let replies = self.io.spawn(async move {
            let replies = client.watch_sessions(sessions).await;
            #[cfg(feature = "test-support")]
            if HOLD_WATCH_REPLIES.load(std::sync::atomic::Ordering::Relaxed) {
                WATCH_REPLIES_HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                while HOLD_WATCH_REPLIES.load(std::sync::atomic::Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            replies
        });
        cx.spawn(async move |this, cx| {
            let replies = match replies.await {
                Ok(Ok(replies)) => replies,
                Ok(Err(e)) => {
                    log::warn!("watching sessions failed: {}", e.message);
                    return;
                }
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| this.replied(watched, &marks, &replies, cx));
        })
        .detach();
    }

    fn replied(
        &mut self,
        watched: bool,
        marks: &[(String, u64)],
        replies: &[SessionRev],
        cx: &mut Context<Self>,
    ) {
        self.serving = watched;
        let models: Vec<Entity<SessionModel>> =
            self.models.iter().filter_map(WeakEntity::upgrade).collect();
        let stirred = replies.iter().any(|reply| {
            models
                .iter()
                .find(|m| m.read(cx).id() == reply.session_id)
                .is_some_and(|m| m.read(cx).stirred(reply))
        });
        self.every = if stirred {
            POLL
        } else {
            (self.every * 2).min(IDLE_POLL)
        };
        let _ = self.timer.send(Timer::Every(self.every));
        for model in models {
            let id = model.read(cx).id().to_string();
            let Some(&(_, sent)) = marks.iter().find(|(m, _)| *m == id) else {
                continue;
            };
            let reply = replies.iter().find(|r| r.session_id == id);
            model.update(cx, |m, cx| m.polled(reply, sent, cx));
        }
    }
}

/// The watch's timers run here: GPUI's test clock only moves when a test advances it.
async fn clock(mut timers: UnboundedReceiver<Timer>, tick: UnboundedSender<()>) {
    let mut every = POLL;
    loop {
        tokio::select! {
            timer = timers.recv() => match timer {
                None => return,
                Some(Timer::Every(d)) => every = d,
                Some(Timer::Schedule) => {
                    tokio::time::sleep(WATCH_DEBOUNCE).await;
                    while let Ok(timer) = timers.try_recv() {
                        if let Timer::Every(d) = timer {
                            every = d;
                        }
                    }
                    if tick.send(()).is_err() {
                        return;
                    }
                }
            },
            () = tokio::time::sleep(every) => {
                if tick.send(()).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Viewers;
    use hyprlayer_core::models::ClientRef;

    fn on(devices: &[&str]) -> Vec<ClientRef> {
        devices
            .iter()
            .map(|d| ClientRef {
                client_id: d.to_string(),
                device: d.to_string(),
            })
            .collect()
    }

    fn devices(v: &Viewers) -> Vec<&str> {
        v.list.iter().map(|c| c.device.as_str()).collect()
    }

    #[test]
    fn a_reply_read_before_a_newer_viewers_event_does_not_undo_it() {
        let mut v = Viewers::default();
        v.heard(&on(&["desk"]));
        let sent = v.mark();
        v.heard(&on(&["desk", "other"]));
        v.polled(&on(&["desk"]), sent);
        assert_eq!(devices(&v), ["desk", "other"]);
    }

    #[test]
    fn a_reply_recovers_a_viewers_event_this_client_missed() {
        let mut v = Viewers::default();
        v.heard(&on(&["desk"]));
        let sent = v.mark();
        v.polled(&on(&["desk", "other"]), sent);
        assert_eq!(devices(&v), ["desk", "other"]);
    }
}
