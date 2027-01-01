//! Port of `sessionStore.ts`: one open session's entry and the pure steps that change it. Each
//! TS `await` is a boundary: a step returns the effects to run, and their result comes back
//! through another step. GPUI-free, so the E2E and the TLA+ mapping can name it.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use hyprlayer_client::session::transcript::{
    Attachment, ItemKind, SessionView, has_pending_permission, is_terminal,
};
use hyprlayer_core::antigravity::AgyPosture;
use hyprlayer_core::models::{LogCursor, QuestionAnswers, SessionLogEntry};
use hyprlayer_core::{Harness, PermissionMode, SessionState, Stage};
use hyprlayer_models::SessionContext;
use hyprlayer_proto::WireError;
use serde::{Deserialize, Serialize};

use super::sync::{Arrival, SyncState, TurnAuthor};
use crate::status_controls::ContextUse;

/// Withdrawn chips must land before the interrupt, or claude starts them as it lands.
pub const STOP_ESCALATION: Duration = Duration::from_secs(3);

/// What a step reads from outside: the clock (ms), this client's id, and fresh message ids.
pub struct Ctx<'a> {
    pub now: f64,
    pub self_id: Option<&'a str>,
    pub mint: &'a dyn Fn() -> String,
    pub send_now: bool,
    pub asks_again: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Timing {
    #[default]
    TurnEnd,
    NextStep,
    Now,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub prompt_name: Option<String>,
    /// Set while the harness holds it for its next step; its echo carries this id.
    #[serde(default)]
    pub client_message_id: Option<String>,
    /// The newest row applied when it was handed to the harness.
    #[serde(default)]
    pub held_after_seq: Option<i64>,
    /// Handed back by a harness that never took it in.
    #[serde(default)]
    pub undelivered: bool,
    #[serde(default)]
    pub unconfirmed: bool,
    #[serde(default)]
    pub cancelling: bool,
    #[serde(default)]
    pub timing: Timing,
    /// The `send_tracked` call it came from; a requeue keeps it.
    #[serde(skip)]
    pub ticket: Option<u64>,
    /// The armed goal this send resumes once it lands.
    #[serde(skip)]
    pub resume: Option<String>,
    #[serde(skip)]
    pub typed: u64,
}

impl QueuedMessage {
    pub fn new(text: String, attachments: Vec<Attachment>, prompt_name: Option<String>) -> Self {
        Self {
            text,
            attachments,
            prompt_name,
            client_message_id: None,
            held_after_seq: None,
            undelivered: false,
            unconfirmed: false,
            cancelling: false,
            timing: Timing::TurnEnd,
            ticket: None,
            resume: None,
            typed: 0,
        }
    }

    fn delivered(&self) -> bool {
        self.client_message_id.is_some()
    }

    fn is(&self, id: &str) -> bool {
        self.client_message_id.as_deref() == Some(id)
    }

    fn unsent(&self) -> Self {
        Self {
            timing: self.timing,
            ticket: self.ticket,
            resume: self.resume.clone(),
            typed: self.typed,
            ..Self::new(
                self.text.clone(),
                self.attachments.clone(),
                self.prompt_name.clone(),
            )
        }
    }
}

/// Where a tracked send waits while nothing has settled it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// On a resume or a pull, or out to the harness.
    Pending,
    /// In the local queue for the turn's end.
    Queued,
}

/// `None` once the send left the entry: handed back, or dropped.
pub fn held(entry: &SessionEntry, ticket: u64) -> Option<Held> {
    let mine = |m: &QueuedMessage| m.ticket == Some(ticket);
    let queued = entry.queued.iter().find(|m| mine(m));
    match queued {
        Some(m) if !m.delivered() => Some(Held::Queued),
        Some(_) => Some(Held::Pending),
        None => (entry.deferred.iter().any(|d| mine(&d.message))
            || entry.unechoed.iter().any(mine))
        .then_some(Held::Pending),
    }
}

/// A landed send's goal is resumed; the copies still waiting on its echo let it go.
pub fn landed(entry: &mut SessionEntry, client_message_id: &str) {
    entry
        .queued
        .iter_mut()
        .chain(entry.unechoed.iter_mut())
        .filter(|m| m.is(client_message_id))
        .for_each(|m| m.resume = None);
}

/// The goal of a send that went straight to the queue, which resumes at once.
pub fn take_queued_resume(entry: &mut SessionEntry, ticket: u64) -> Option<String> {
    entry
        .queued
        .iter_mut()
        .find(|m| m.ticket == Some(ticket) && !m.delivered())
        .and_then(|m| m.resume.take())
}

/// TS's `channels.has`, split: a resume in flight is not yet a stream to send on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Link {
    Detached,
    Resuming,
    Attached,
}

/// TS's `pulls` and `repull`: one pull per session, and whether one more is owed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    Idle,
    Running {
        again: bool,
        /// The last other device whose rows this pull applied.
        device: Option<String>,
        first_seq: Option<i64>,
    },
}

/// A send waiting on a resume or a pull, as TS's `await resumeSession`/`await pullNow`.
#[derive(Debug, Clone, PartialEq)]
pub struct Deferred {
    pub message: QueuedMessage,
    pub how: Later,
    pub until: Until,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Later {
    /// `queued`: a flush holds the slot for it.
    Deliver {
        queued: bool,
    },
    HandOver {
        now: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    None,
    AnsweredHere,
    // WHY: OpenCode 2.6.7 never reads a message that arrives as an ask is refused.
    AskSettled,
    HandedBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    Resumed,
    Pulled,
}

pub struct SessionEntry {
    pub id: String,
    pub lead: bool,
    pub view: SessionView,
    pub workstream_id: String,
    pub stage: Stage,
    /// Known once a stream attaches; it decides how a message sent mid-turn travels.
    pub harness: Option<Harness>,
    pub opened_as: Harness,
    pub measured: Option<SessionContext>,
    pub auto_allow: Vec<String>,
    pub live: bool,
    pub link: Link,
    /// Set only while `Resuming`.
    pub owed: Option<Owed>,
    pub permission_mode: Option<PermissionMode>,
    pub confirmed_permission_mode: Option<PermissionMode>,
    /// The harness's own plan mode, layered over `permission_mode`.
    pub planning: bool,
    pub hold: Hold,
    pub typed: u64,
    pub queued: Vec<QueuedMessage>,
    pub unechoed: Vec<QueuedMessage>,
    pub send_receipts: HashMap<String, bool>,
    /// A successor Lead has answered for this session: it is sent to without a resume.
    pub handed_over: bool,
    pub working_since: Option<f64>,
    pub awaiting_since: Option<f64>,
    /// Highest log seq in the view; a rewind's reload lowers it, since the rewind reuses seqs.
    pub applied_seq: i64,
    /// Where a catch-up read resumes: the last raw row folded, pulled or applied live.
    pub cursor: LogCursor,
    pub turn_author: TurnAuthor,
    /// Another device's items, waiting for the user to pull them.
    pub held: Vec<Arrival>,
    /// Only a sync server keeps one.
    pub sync: Option<SyncState>,
    /// When the revision this view lacks last moved.
    pub held_at: Option<f64>,
    pub draft: bool,
    /// Set by Stop until the user sends again: what comes back meanwhile is theirs to edit.
    pub stopped: bool,
    pub stop_unsettled: Option<f64>,
    pub pull: Pull,
    /// TS's `reloads`: a whole re-read after a rewind is running.
    pub reloading: bool,
    pub rewinding: Option<u64>,
    /// TS's `flushing`: one queued message is on its way.
    pub flushing: bool,
    pub deferred: Vec<Deferred>,
    /// Where the last pull's turns from another device begin.
    pub divider: Option<Divider>,
}

impl SessionEntry {
    pub fn context_use(&self) -> Option<ContextUse> {
        let context = self.measured.or_else(|| {
            self.view.context_tokens.map(|tokens| SessionContext {
                tokens,
                window: self.view.context_window,
                percent: None,
            })
        })?;
        ContextUse::of_session(self.harness.unwrap_or(self.opened_as), context)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Divider {
    pub seq: i64,
    pub device: String,
}

/// What opening a session knows before its log is read.
pub struct Meta {
    pub id: String,
    pub lead: bool,
    pub workstream_id: String,
    pub stage: Stage,
    pub harness: Harness,
    pub permission_mode: Option<PermissionMode>,
    pub unsent: Unsent,
}

/// TS's `keepUnsent`: the sends an entry holds, saved for the session's next open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Unsent {
    pub queued: Vec<QueuedMessage>,
    pub unechoed: Vec<QueuedMessage>,
    // WHY: never sent, and kept until the composer's draft is on disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returned: Vec<QueuedMessage>,
}

impl Unsent {
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty() && self.unechoed.is_empty() && self.returned.is_empty()
    }
}

pub fn unsent(entry: &SessionEntry) -> Unsent {
    let mut queued: Vec<_> = (entry.deferred.iter().map(|d| &d.message))
        .chain(&entry.queued)
        .cloned()
        .collect();
    queued.sort_by_key(|m| m.typed);
    Unsent {
        queued,
        unechoed: entry.unechoed.clone(),
        returned: Vec::new(),
    }
}

pub fn settled(entry: &SessionEntry) -> bool {
    entry.link == Link::Detached
        && entry.deferred.is_empty()
        && entry.unechoed.is_empty()
        && !entry.queued.iter().any(QueuedMessage::delivered)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revs {
    pub rev: u64,
    pub reset_rev: u64,
}

/// Rows read from the log, oldest first.
#[derive(Debug, Clone)]
pub struct Read {
    pub entries: Vec<SessionLogEntry>,
    pub cursor: LogCursor,
    /// Set when read through `list_session_turns`; they match the rows read.
    pub revs: Option<Revs>,
    /// Every ask a tail read's live harness waits on, when the server says.
    pub open: Option<Vec<String>>,
}

/// A catch-up read past the held cursor, or the whole log.
#[derive(Debug, Clone)]
pub enum Fetched {
    Onto(Read),
    Whole(Read),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    /// Attach at the entry's cursor: its view is current.
    None,
    CatchUp,
    Whole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFor {
    Resume {
        attempt: u8,
    },
    /// A session with no live harness: fold only.
    Refresh,
}

/// What a failed direct send restores (`unsentTurn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendBase {
    pub applied_seq: i64,
    pub streaming: bool,
    pub turn_author: TurnAuthor,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SendHow {
    /// `queued`: a flush sent it.
    Direct {
        item_id: String,
        base: SendBase,
        queued: bool,
    },
    HandOver {
        now: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub client_message_id: String,
    pub message: QueuedMessage,
    pub base_rev: Option<u64>,
    pub how: SendHow,
}

/// An answer closes its ask before it is sent; this reopens one the server never got.
#[derive(Debug, Clone, PartialEq)]
pub struct Undo {
    pub before: Box<SessionView>,
    pub answered: Box<SessionView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decline {
    Question(String),
    Permission(String),
}

/// What a relaunch runs on; `None` keeps the session's own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Relaunch {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// A status-bar pick made while a stream opened, for the harness it brings up; the mode it picked
/// is the entry's.
#[derive(Debug, Clone, PartialEq)]
pub enum Owed {
    /// Claude switches modes in place.
    Mode,
    Relaunch(Relaunch),
}

#[derive(Debug, Clone)]
pub enum Effect {
    ReadLog {
        fold: Fold,
        purpose: ReadFor,
    },
    /// Attach the stream at the entry's cursor.
    Attach {
        attempt: u8,
    },
    /// Drop the stream this entry no longer follows.
    Detach,
    /// Relaunch the harness on a fresh stream, then send `resend`.
    Restart {
        relaunch: Relaunch,
        resend: Option<QueuedMessage>,
    },
    /// Claude switches modes in place.
    SetPermissionMode(PermissionMode),
    /// With no harness live, the row carries a model pick to the next launch.
    SetModel {
        model: String,
        effort: Option<String>,
    },
    /// Rewind the session to before its `user_turn`th user message, on a fresh stream.
    Rewind {
        user_turn: u32,
    },
    Send(Outgoing),
    SendWaitingNow,
    Cancel {
        client_message_id: String,
    },
    Withdraw {
        client_message_ids: Vec<String>,
    },
    Respond {
        request_id: String,
        allow: bool,
        message: Option<String>,
        undo: Undo,
    },
    Answer {
        request_id: String,
        answers: QuestionAnswers,
        undo: Undo,
    },
    /// The declines go out first, in order; `check` re-checks the turn after `STOP_ESCALATION`.
    Interrupt {
        declines: Vec<Decline>,
        check: Option<f64>,
    },
    /// `for_stop`: Stop's escalation, which leaves the session revivable by its agents.
    Kill {
        for_stop: bool,
    },
    ReadPage {
        cursor: LogCursor,
    },
    /// Re-read the whole log: a rewind reused the seqs this view holds.
    Reload,
    RetryIn(Duration),
    Watch,
    FlashSynced {
        device: String,
    },
    /// Back to the composer: after a Stop, or a send that failed.
    Returned(Vec<QueuedMessage>),
    Failed(WireError),
    NeedsYou,
}

/// Messages the harness will never take in (`handedBackBy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandBack {
    /// It declined this one.
    Declined(String),
    /// Its process ended holding them.
    All,
    Logged {
        declined: HashSet<String>,
        ended: i64,
    },
}

impl HandBack {
    fn takes(&self, m: &QueuedMessage) -> bool {
        match self {
            HandBack::Declined(id) => m.is(id),
            HandBack::All => true,
            HandBack::Logged { declined, ended } => {
                m.held_after_seq.is_some_and(|seq| seq < *ended)
                    || m.client_message_id
                        .as_ref()
                        .is_some_and(|id| declined.contains(id))
            }
        }
    }
}

pub fn is_busy(view: &SessionView) -> bool {
    if is_terminal(view.state) {
        return false;
    }
    matches!(
        view.state,
        SessionState::Starting | SessionState::AwaitingPermission | SessionState::AwaitingQuestion
    ) || view.streaming
        || has_pending_permission(view)
        || view.pending_question.is_some()
}

pub fn is_working(view: &SessionView) -> bool {
    if is_terminal(view.state)
        || matches!(
            view.state,
            SessionState::AwaitingPermission | SessionState::AwaitingQuestion
        )
        || has_pending_permission(view)
        || view.pending_question.is_some()
    {
        return false;
    }
    view.state == SessionState::Starting || view.streaming
}

pub fn asks(view: &SessionView, request: &str) -> bool {
    (view.pending_question.as_ref()).is_some_and(|q| q.request_id == request)
        || view.items.iter().any(|it| {
            matches!(&it.kind, ItemKind::Permission { request_id, decision: None, .. } if request_id == request)
        })
}

pub fn decided(view: &SessionView, request: &str) -> bool {
    // WHY: a relaunched harness can number its asks from the start again.
    !asks(view, request) && view.items.iter().any(|it| {
        matches!(&it.kind, ItemKind::Permission { request_id, decision: Some(_), .. } if request_id == request)
    })
}

pub fn is_awaiting(view: &SessionView) -> bool {
    matches!(
        view.state,
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion
    ) || has_pending_permission(view)
        || view.pending_question.is_some()
}

pub(super) use crate::format::truthy;

pub(super) fn agy_lead_runs_in_default(entry: &SessionEntry) -> bool {
    entry.lead
        && entry.harness.unwrap_or(entry.opened_as) == Harness::Antigravity
        && entry.permission_mode.is_some_and(|m| {
            m != PermissionMode::Default && AgyPosture::for_lead(m).acp_mode == "default"
        })
}

pub(super) fn epoch_advanced(error: &WireError) -> bool {
    error.code == "session_epoch_advanced"
}

/// `setEntry`'s derived clocks.
pub(super) fn stamp(entry: &mut SessionEntry, now: f64) {
    entry.working_since = is_working(&entry.view).then(|| entry.working_since.unwrap_or(now));
    entry.awaiting_since = is_awaiting(&entry.view).then(|| entry.awaiting_since.unwrap_or(now));
}

mod controls;
mod delivery;
mod dispatch;
mod restore;
mod sync;

pub use controls::{
    AuthWatch, Logins, allow_for_session, answer_question, apply_model, apply_permission_mode,
    interrupt_session, is_auto_allowed, kill_session, message_stopped_by_auth, open_auth_prompt,
    open_failed_start, reopen_ask, respond_permission, restarted, retry_auth, rewind, rewound,
    stop_check, stop_session, user_turn, withdrawn,
};
pub use delivery::{
    can_cut_to_send, cancel_queued_message, cancelled, deliver_message, flush_queued_message,
    forwarded, hand_back, hand_over, handed_back_by, reask, send_failed, send_message,
    send_waiting_now, settle_delivered,
};
pub use dispatch::{apply_event, apply_held, dispatch, trim_held};
pub use restore::{
    Attached, Folded, attach_failed, attached, fold_log, fold_onto, follow, read_failed,
    read_landed, restore, resume, resync,
};
pub use sync::{
    gone, lifecycle, note_composer_input, polled, pull_failed, pull_now, pull_once, pull_page,
    reload, reload_failed, reset, retry_due, revised, stream_lost, sync_input, unflash,
};
