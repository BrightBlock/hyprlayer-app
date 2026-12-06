//! Port of `sessionStore.ts`: one open session's entry and the pure steps that change it. Each
//! TS `await` is a boundary: a step returns the effects to run, and their result comes back
//! through another step. GPUI-free, so the E2E and the TLA+ mapping can name it.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use hyprlayer_client::session::sync::merge_entries;
use hyprlayer_client::session::transcript::{
    add_user_message, cancel_pending_prompts, has_pending_permission, is_terminal, parked_state,
    reduce_event, resolve_permission, resolve_question, restored_view, settle_unwaited_asks,
    Attachment, ItemKind, PermissionDecision, SessionView, TranscriptItem,
};
use hyprlayer_core::models::{
    ClientRef, ExitOutcome, LogCursor, QuestionAnswers, RevisedTurn, SessionLogEntry, SessionRev,
    SessionStreamItem, SessionTurns,
};
use hyprlayer_core::{Harness, PermissionMode, SessionEvent, SessionState, Stage};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::SessionFrame;
use serde::{Deserialize, Serialize};

use super::rows::{is_auth_exit, GOAL_PROMPT};
use super::sync::{
    attributed, author_of, held_summary, route, transition, turn_author_after, turn_openers,
    Arrival, PendingTurn, Route, RouteContext, SyncEffect, SyncInput, SyncState, TurnAuthor,
};

/// Withdrawn chips must land before the interrupt, or claude starts them as it lands.
pub const STOP_ESCALATION: Duration = Duration::from_secs(3);

/// What a step reads from outside: the clock (ms), this client's id, and fresh message ids.
pub struct Ctx<'a> {
    pub now: f64,
    pub self_id: Option<&'a str>,
    pub mint: &'a dyn Fn() -> String,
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
    /// The `send_tracked` call it came from; a requeue keeps it.
    #[serde(skip)]
    pub ticket: Option<u64>,
    /// The armed goal this send resumes once it lands.
    #[serde(skip)]
    pub resume: Option<String>,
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
            ticket: None,
            resume: None,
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
            ticket: self.ticket,
            resume: self.resume.clone(),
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
        front: bool,
        steer: bool,
        queued: bool,
    },
    Steer {
        front: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    Resumed,
    Pulled,
}

pub struct SessionEntry {
    pub id: String,
    pub view: SessionView,
    pub workstream_id: String,
    pub stage: Stage,
    /// Known once a stream attaches; it decides how a message sent mid-turn travels.
    pub harness: Option<Harness>,
    pub auto_allow: Vec<String>,
    pub live: bool,
    pub link: Link,
    /// Set only while `Resuming`.
    pub owed: Option<Owed>,
    pub permission_mode: Option<PermissionMode>,
    /// The harness's own plan mode, layered over `permission_mode`.
    pub planning: bool,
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
    pub pull: Pull,
    /// TS's `reloads`: a whole re-read after a rewind is running.
    pub reloading: bool,
    /// TS's `flushing`: one queued message is on its way.
    pub flushing: bool,
    pub deferred: Vec<Deferred>,
    /// Where the last pull's turns from another device begin.
    pub divider: Option<Divider>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Divider {
    pub seq: i64,
    pub device: String,
}

/// What opening a session knows before its log is read.
pub struct Meta {
    pub id: String,
    pub workstream_id: String,
    pub stage: Stage,
    pub permission_mode: Option<PermissionMode>,
    pub unsent: Unsent,
}

/// TS's `keepUnsent`: the sends an entry holds, saved for the session's next open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Unsent {
    pub queued: Vec<QueuedMessage>,
    pub unechoed: Vec<QueuedMessage>,
}

impl Unsent {
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty() && self.unechoed.is_empty()
    }
}

/// A send still waiting on a resume or a pull is kept unsent, at the front when a flush took it from there.
pub fn unsent(entry: &SessionEntry) -> Unsent {
    let (front, back): (Vec<_>, Vec<_>) = entry.deferred.iter().partition(|d| {
        matches!(
            d.how,
            Later::Deliver { front: true, .. } | Later::Steer { front: true }
        )
    });
    let queued = front
        .into_iter()
        .map(|d| &d.message)
        .chain(&entry.queued)
        .chain(back.into_iter().map(|d| &d.message))
        .cloned()
        .collect();
    Unsent {
        queued,
        unechoed: entry.unechoed.clone(),
    }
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
    Steer,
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
        check: bool,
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
    /// A logged exit or relaunch newer than when each was handed over dropped them.
    HeldBefore(i64),
}

impl HandBack {
    fn takes(&self, m: &QueuedMessage) -> bool {
        match self {
            HandBack::Declined(id) => m.is(id),
            HandBack::All => true,
            HandBack::HeldBefore(ended) => m.held_after_seq.is_some_and(|seq| seq < *ended),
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

pub fn is_awaiting(view: &SessionView) -> bool {
    matches!(
        view.state,
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion
    ) || has_pending_permission(view)
        || view.pending_question.is_some()
}

fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

fn close_open_assistant(items: &mut [TranscriptItem]) {
    let open = items.iter_mut().rev().find_map(|it| match &mut it.kind {
        ItemKind::Assistant {
            streaming: streaming @ true,
            parent_id,
            ..
        } if !truthy(parent_id) => Some(streaming),
        _ => None,
    });
    if let Some(streaming) = open {
        *streaming = false;
    }
}

fn epoch_advanced(error: &WireError) -> bool {
    error.code == "session_epoch_advanced"
}

/// `setEntry`'s derived clocks.
fn stamp(entry: &mut SessionEntry, now: f64) {
    entry.working_since = is_working(&entry.view).then(|| entry.working_since.unwrap_or(now));
    entry.awaiting_since = is_awaiting(&entry.view).then(|| entry.awaiting_since.unwrap_or(now));
}

/// Who opened a fold's turns, and where it ended.
pub struct Folded {
    pub view: SessionView,
    pub cursor: LogCursor,
    pub applied_seq: i64,
    pub turn_author: TurnAuthor,
}

/// `foldLog`: the log stores no attachments, so they come back from the items already shown.
pub fn fold_log(
    read: &Read,
    previous: &[TranscriptItem],
    counter: u64,
    self_id: Option<&str>,
) -> Folded {
    let attachments: HashMap<&str, &Vec<Attachment>> = previous
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::User {
                client_message_id: Some(id),
                attachments,
                ..
            } if !id.is_empty() => Some((id.as_str(), attachments)),
            _ => None,
        })
        .collect();
    let mut view = SessionView::new(SessionState::Starting);
    view.counter = counter;
    let mut applied_seq = -1;
    for stored in &read.entries {
        applied_seq = applied_seq.max(stored.seq);
        reduce_event(&mut view, &stored.event, Some(stored.seq));
        view.note_time(&stored.event, stored.created_at);
        if !matches!(stored.event, SessionEvent::UserMessage { .. }) {
            continue;
        }
        if let Some(ItemKind::User {
            created_at,
            attachments: shown,
            client_message_id,
            ..
        }) = view.items.last_mut().map(|it| &mut it.kind)
        {
            created_at.get_or_insert(stored.created_at);
            if let Some(kept) = client_message_id
                .as_deref()
                .and_then(|id| attachments.get(id))
            {
                shown.clone_from(kept);
            }
        }
    }
    Folded {
        view,
        cursor: read.cursor,
        applied_seq,
        turn_author: turn_openers(&read.entries, -1, self_id)
            .turn_author
            .unwrap_or_default(),
    }
}

/// `foldOnto`: the held view plus the rows after its cursor; `None` when they cross a rewind.
pub fn fold_onto(entry: &SessionEntry, read: &Read, self_id: Option<&str>) -> Option<Folded> {
    let before = entry.applied_seq;
    let mut view = entry.view.clone();
    // An attach seeds a live turn's text again, and a dead turn's never reaches the log.
    view.items.retain(|it| {
        !matches!(&it.kind, ItemKind::Assistant { streaming: true, parent_id, .. } if !truthy(parent_id))
    });
    view.compacting = false;
    let merged = merge_entries(view, before, &read.entries);
    if merged.reset {
        return None;
    }
    let opened = turn_openers(&read.entries, before, self_id).turn_author;
    Some(Folded {
        view: merged.view,
        cursor: read.cursor,
        applied_seq: merged.applied_seq,
        turn_author: opened.unwrap_or(entry.turn_author),
    })
}

fn apply_fold(entry: &mut SessionEntry, folded: Folded) {
    entry.view = folded.view;
    entry.cursor = folded.cursor;
    entry.applied_seq = folded.applied_seq;
    entry.turn_author = folded.turn_author;
}

/// A fold to the log's end replaces everything held: those rows are in it, or the reload discarded them.
fn fold_loaded(entry: &mut SessionEntry, read: &Read, ctx: &Ctx) -> Vec<Effect> {
    entry.held.clear();
    match read.revs {
        Some(Revs { rev, reset_rev }) => {
            sync_input(entry, SyncInput::Loaded { rev, reset_rev }, ctx)
        }
        None => Vec::new(),
    }
}

/// `restoreSessionIfNeeded`: the log folded, its asks settled, the kept sends settled against it,
/// and a live session resumed at its cursor.
pub fn restore(meta: Meta, read: &Read, live: bool, ctx: &Ctx) -> (SessionEntry, Vec<Effect>) {
    let folded = fold_log(read, &[], 0, ctx.self_id);
    let mut view = folded.view;
    if let (true, Some(open)) = (live, &read.open) {
        settle_unwaited_asks(&mut view, &open.iter().cloned().collect());
    }
    let mut entry = SessionEntry {
        id: meta.id,
        view: restored_view(view, live),
        workstream_id: meta.workstream_id,
        stage: meta.stage,
        harness: None,
        auto_allow: Vec::new(),
        live: false,
        link: Link::Detached,
        owed: None,
        permission_mode: meta.permission_mode,
        planning: false,
        queued: meta.unsent.queued,
        unechoed: meta.unsent.unechoed,
        send_receipts: HashMap::new(),
        handed_over: false,
        working_since: None,
        awaiting_since: None,
        applied_seq: folded.applied_seq,
        cursor: folded.cursor,
        turn_author: folded.turn_author,
        held: Vec::new(),
        sync: None,
        held_at: None,
        draft: false,
        stopped: false,
        pull: Pull::Idle,
        reloading: false,
        flushing: false,
        deferred: Vec::new(),
        divider: None,
    };
    stamp(&mut entry, ctx.now);
    let mut effects = fold_loaded(&mut entry, read, ctx);
    effects.extend(settle_folded(&mut entry, ctx));
    if live {
        effects.extend(resume(&mut entry, Fold::None));
    }
    (entry, effects)
}

/// `resumeSession`, single-flight: two resumes would each attach and every event land twice.
pub fn resume(entry: &mut SessionEntry, fold: Fold) -> Vec<Effect> {
    if entry.link != Link::Detached {
        return Vec::new();
    }
    entry.link = Link::Resuming;
    if fold == Fold::None {
        entry.live = true;
        entry.view.state = SessionState::Starting;
        return vec![Effect::Attach { attempt: 1 }];
    }
    vec![Effect::ReadLog {
        fold,
        purpose: ReadFor::Resume { attempt: 1 },
    }]
}

/// A read for a resume or a refresh landed; `foldAndWriteEntry` and `resync`'s idle branch.
pub fn read_landed(
    entry: &mut SessionEntry,
    purpose: ReadFor,
    fetched: Fetched,
    ctx: &Ctx,
) -> Vec<Effect> {
    if purpose == ReadFor::Refresh && entry.link != Link::Detached {
        return finish_reload(entry, ctx);
    }
    let (folded, read) = match fetched {
        Fetched::Onto(read) => match fold_onto(entry, &read, ctx.self_id) {
            Some(folded) => (folded, read),
            None => {
                return vec![Effect::ReadLog {
                    fold: Fold::Whole,
                    purpose,
                }]
            }
        },
        Fetched::Whole(read) => (fold_log(&read, &entry.view.items, 0, ctx.self_id), read),
    };
    apply_fold(entry, folded);
    let effects = match purpose {
        ReadFor::Resume { attempt } => {
            entry.live = true;
            entry.view.state = SessionState::Starting;
            let mut effects = fold_loaded(entry, &read, ctx);
            effects.push(Effect::Attach { attempt });
            effects
        }
        ReadFor::Refresh => {
            entry.view = restored_view(std::mem::replace(&mut entry.view, idle_view()), false);
            entry.live = false;
            let mut effects = fold_loaded(entry, &read, ctx);
            effects.extend(settle_folded(entry, ctx));
            effects.extend(finish_reload(entry, ctx));
            effects
        }
    };
    stamp(entry, ctx.now);
    effects
}

pub fn read_failed(
    entry: &mut SessionEntry,
    purpose: ReadFor,
    error: WireError,
    ctx: &Ctx,
) -> Vec<Effect> {
    let mut effects = Vec::new();
    if let ReadFor::Resume { .. } = purpose {
        entry.link = Link::Detached;
        effects.extend(abandon_resumed(entry));
        effects.extend(settle_owed(entry));
    }
    effects.push(Effect::Failed(error));
    effects.extend(finish_reload(entry, ctx));
    effects
}

fn idle_view() -> SessionView {
    SessionView::new(SessionState::Idle)
}

/// What the attach answered.
pub struct Attached {
    pub harness: Harness,
    pub permission_mode: Option<PermissionMode>,
    pub turn_started_at: Option<f64>,
}

/// The rest of `resumeOnce` once the stream is up. What it already replayed lands first, as TS's
/// `activate` dispatches it: a replayed exit would hand back a send made after the attach.
pub fn attached(
    entry: &mut SessionEntry,
    attach: Attached,
    replayed: Vec<SessionFrame>,
    ctx: &Ctx,
) -> Vec<Effect> {
    entry.link = Link::Attached;
    show_open_turn(entry, attach.turn_started_at);
    let mut effects: Vec<Effect> = replayed
        .into_iter()
        .flat_map(|frame| dispatch(entry, frame, ctx))
        .collect();
    // A mode picked while it came up is the one to keep.
    if entry.owed.is_none() {
        adopt_running_mode(entry, attach.permission_mode);
    }
    entry.harness = Some(attach.harness);
    effects.extend(settle_folded(entry, ctx));
    effects.extend(settle_owed(entry));
    // Relaunching for that pick: the sends wait for the harness that replaces this one.
    if entry.link == Link::Resuming {
        stamp(entry, ctx.now);
        return effects;
    }
    let delivering = entry.deferred.iter().any(|d| d.until == Until::Resumed);
    // A quiet claude resume emits no init event.
    if !is_terminal(entry.view.state) && !entry.view.streaming {
        close_open_assistant(&mut entry.view.items);
        entry.view.streaming = false;
        entry.view.state = parked_state(&entry.view);
        // A resume for a send must not flush a queued message ahead of it.
        if !delivering {
            effects.extend(flush_queued_message(entry, ctx));
        }
    }
    stamp(entry, ctx.now);
    effects.extend(resolve(entry, Until::Resumed, ctx));
    effects.extend(finish_reload(entry, ctx));
    effects
}

pub fn attach_failed(
    entry: &mut SessionEntry,
    error: WireError,
    attempt: u8,
    ctx: &Ctx,
) -> Vec<Effect> {
    if attempt == 1 && epoch_advanced(&error) {
        return vec![Effect::ReadLog {
            fold: Fold::Whole,
            purpose: ReadFor::Resume { attempt: 2 },
        }];
    }
    entry.link = Link::Detached;
    entry.live = false;
    entry.view.state = SessionState::Idle;
    stamp(entry, ctx.now);
    let mut effects = abandon_resumed(entry);
    effects.extend(settle_owed(entry));
    effects.push(Effect::Failed(error));
    effects.extend(finish_reload(entry, ctx));
    effects
}

/// The log can't say whether its last turn still runs; the attach can. A view parked on an ask
/// stays parked rather than showing a running turn.
fn show_open_turn(entry: &mut SessionEntry, started_at: Option<f64>) {
    if started_at.is_none()
        || is_terminal(entry.view.state)
        || entry.view.pending_question.is_some()
        || has_pending_permission(&entry.view)
    {
        return;
    }
    entry.view.streaming = true;
    entry.view.state = SessionState::Running;
}

// "Auto" (None) never disagrees; only an explicit mode can be stale.
fn adopt_running_mode(entry: &mut SessionEntry, running: Option<PermissionMode>) {
    if let (Some(running), Some(_)) = (running, entry.permission_mode) {
        entry.permission_mode = Some(running);
    }
}

/// The server runs a session this tab holds detached: read past the cursor and attach.
pub fn follow(entry: &mut SessionEntry) -> Vec<Effect> {
    if entry.link != Link::Detached {
        return Vec::new();
    }
    resync(entry, true, true)
}

/// `resync`: drop the stream, then re-read past the cursor (or all of it) and attach if live.
pub fn resync(entry: &mut SessionEntry, live: bool, catch_up: bool) -> Vec<Effect> {
    // A resume in flight already reads and attaches; a reload waiting on this one finishes with it.
    if entry.link == Link::Resuming {
        return Vec::new();
    }
    let mut effects = Vec::new();
    if entry.link == Link::Attached {
        entry.link = Link::Detached;
        effects.push(Effect::Detach);
    }
    let fold = if catch_up { Fold::CatchUp } else { Fold::Whole };
    if live {
        effects.extend(resume(entry, fold));
    } else {
        effects.push(Effect::ReadLog {
            fold,
            purpose: ReadFor::Refresh,
        });
    }
    effects
}

pub fn dispatch(entry: &mut SessionEntry, frame: SessionFrame, ctx: &Ctx) -> Vec<Effect> {
    // A server without sync sends no rev: everything applies as it arrives.
    let item = match frame {
        SessionFrame::Bare(event) => return apply_event(entry, &event, None, ctx),
        SessionFrame::Item(item) => item,
    };
    let routed = route(
        &item,
        &RouteContext {
            self_id: ctx.self_id,
            applied_seq: entry.applied_seq,
            held: entry.held.len(),
            own_turn_streaming: entry.view.streaming && entry.turn_author == TurnAuthor::Own,
        },
    );
    match routed {
        Route::Reset => {
            let reset_rev = entry.sync.as_ref().map_or(0, |s| s.reset_rev);
            if item.rev > reset_rev {
                sync_input(entry, SyncInput::Reset, ctx)
            } else {
                Vec::new()
            }
        }
        Route::Apply => apply_synced(entry, &item, ctx),
        Route::Hold => hold_item(
            entry,
            Arrival {
                item,
                received_at: ctx.now,
            },
            ctx,
        ),
        Route::Flush => {
            let (_, mut effects) = apply_held(entry, ctx);
            effects.extend(apply_synced(entry, &item, ctx));
            effects
        }
        Route::Skip | Route::Drop => Vec::new(),
    }
}

fn apply_synced(entry: &mut SessionEntry, item: &SessionStreamItem, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = apply_event(entry, &item.event, Some(item), ctx);
    // Most items repeat the rev already applied; partial text arrives per token.
    if entry.sync.as_ref().is_none_or(|s| item.rev > s.local_rev) {
        effects.extend(sync_input(entry, SyncInput::Applied { rev: item.rev }, ctx));
    }
    effects
}

fn hold_item(entry: &mut SessionEntry, arrival: Arrival, ctx: &Ctx) -> Vec<Effect> {
    let exits = matches!(arrival.item.event, SessionEvent::Exited { .. });
    let ends = matches!(arrival.item.event, SessionEvent::TurnDone { .. });
    entry.held.push(arrival);
    let mut effects = report_held(entry, ctx);
    // An exit ends the stream a later flush would ride; a queued message waits on this turn's end.
    if !(exits || (ends && !entry.queued.is_empty())) {
        return effects;
    }
    // A pull mid-read already applied what it held.
    if let Pull::Running { again, .. } = &mut entry.pull {
        *again = true;
    } else {
        effects.extend(pull_now(entry, ctx));
    }
    effects
}

fn report_held(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if entry.held.is_empty() {
        return Vec::new();
    }
    let summary = held_summary(&entry.held);
    let rev = summary
        .rev
        .or(entry.sync.as_ref().map(|s| s.local_rev))
        .unwrap_or(0);
    sync_input(
        entry,
        SyncInput::Remote {
            rev,
            turns: summary.turns,
            device: summary.device,
            working: summary.working,
            flushable: summary.flushable,
            attached: false,
            own: false,
        },
        ctx,
    )
}

/// In arrival order, through the same path a live item takes.
pub fn apply_held(entry: &mut SessionEntry, ctx: &Ctx) -> (Vec<Arrival>, Vec<Effect>) {
    let queue = std::mem::take(&mut entry.held);
    let mut effects = Vec::new();
    for arrival in &queue {
        effects.extend(apply_synced(entry, &arrival.item, ctx));
        if !matches!(arrival.item.event, SessionEvent::UserMessage { .. }) {
            continue;
        }
        // A live user message has no createdAt; when it arrived is the closest stand-in.
        if let Some(TranscriptItem {
            seq,
            kind:
                ItemKind::User {
                    created_at: at @ None,
                    ..
                },
            ..
        }) = entry.view.items.last_mut()
        {
            if *seq == arrival.item.seq {
                *at = Some(arrival.received_at);
            }
        }
    }
    (queue, effects)
}

pub fn trim_held(entry: &mut SessionEntry, applied_seq: i64) {
    entry
        .held
        .retain(|a| a.item.seq.is_none_or(|seq| seq > applied_seq));
}

pub fn apply_event(
    entry: &mut SessionEntry,
    event: &SessionEvent,
    synced: Option<&SessionStreamItem>,
    ctx: &Ctx,
) -> Vec<Effect> {
    let was_needs_you = is_awaiting(&entry.view);
    let was_streaming = entry.view.streaming;
    let seq = synced.and_then(|item| item.seq);
    reduce_event(&mut entry.view, event, seq);
    entry
        .view
        .note_time(event, synced.and_then(|i| i.created_at).unwrap_or(ctx.now));
    mode_fields(entry, event);
    if let SessionEvent::UserMessage {
        client_message_id: Some(id),
        ..
    } = event
    {
        if !id.is_empty() {
            settle_delivered(entry, id, ctx.now);
            settle_unechoed(entry, &HashSet::from([id.as_str()]));
        }
    }
    let mut effects = Vec::new();
    let handed = handed_back_by(event);
    if let Some(which) = &handed {
        // A live relaunch follows its exit, which already handed these back; a later one may be this send's own resume.
        let unechoed = !matches!(event, SessionEvent::Relaunched { .. });
        effects.extend(hand_back(entry, which, unechoed).1);
    }
    if let Some(item) = synced {
        if let Some(seq) = seq.filter(|seq| *seq > entry.applied_seq) {
            entry.applied_seq = seq;
            if let Some(created_at) = item.created_at {
                entry.cursor = LogCursor::After { seq, created_at };
            }
        }
        entry.turn_author = turn_author_after(entry.turn_author, item, ctx.self_id, was_streaming);
    }
    stamp(entry, ctx.now);

    let auto_allowed = match event {
        SessionEvent::PermissionAsk { tool_name, .. } => entry.auto_allow.contains(tool_name),
        _ => false,
    };
    // Another device is driving this turn; its user answers the prompt there.
    if !was_needs_you
        && is_awaiting(&entry.view)
        && !auto_allowed
        && entry.turn_author != TurnAuthor::Other
    {
        effects.push(Effect::NeedsYou);
    }
    if let (true, SessionEvent::PermissionAsk { request_id, .. }) = (auto_allowed, event) {
        effects.extend(respond_permission(entry, request_id, true, None, ctx));
    }
    let declined = matches!(event, SessionEvent::CommandLifecycle { .. }) && handed.is_some();
    // A decline can land after the turn it missed has ended.
    if matches!(event, SessionEvent::TurnDone { .. }) || declined {
        effects.extend(flush_queued_message(entry, ctx));
    }
    if matches!(event, SessionEvent::Exited { .. }) {
        effects.extend(end_stream(entry));
        // Its successor's reply came first, while a prompt this exit cancels still held the queue.
        if entry.handed_over {
            effects.extend(flush_queued_message(entry, ctx));
        }
    }
    effects
}

// Live-only: the server never persists mode events, so a replayed log has none.
fn mode_fields(entry: &mut SessionEntry, event: &SessionEvent) {
    match event {
        SessionEvent::PermissionModeChanged { mode } => entry.permission_mode = Some(*mode),
        SessionEvent::PlanModeChanged { active } => entry.planning = *active,
        SessionEvent::Relaunched { .. } | SessionEvent::Exited { .. } => entry.planning = false,
        _ => {}
    }
}

/// The session exited: its stream is dead, whether the exit came on it or in a pulled page.
fn end_stream(entry: &mut SessionEntry) -> Vec<Effect> {
    entry.live = false;
    if entry.link == Link::Detached {
        return Vec::new();
    }
    entry.link = Link::Detached;
    vec![Effect::Detach]
}

pub fn handed_back_by(event: &SessionEvent) -> Option<HandBack> {
    match event {
        SessionEvent::CommandLifecycle {
            command_uuid,
            state,
        } if state == "cancelled" => Some(HandBack::Declined(command_uuid.clone())),
        SessionEvent::Exited { .. } | SessionEvent::Relaunched { .. } => Some(HandBack::All),
        _ => None,
    }
}

/// Back to the local queue, which sends them once the session is idle; after Stop, to the
/// composer instead. `true` when anything came back.
pub fn hand_back(
    entry: &mut SessionEntry,
    which: &HandBack,
    unechoed: bool,
) -> (bool, Vec<Effect>) {
    let receipts = &mut entry.send_receipts;
    let mut back: Vec<bool> = entry
        .queued
        .iter()
        .map(|m| m.delivered() && which.takes(m) && !defer_hand_back(receipts, m))
        .collect();
    for (m, _) in entry.queued.iter_mut().zip(&back).filter(|(_, b)| **b) {
        m.client_message_id = None;
    }
    if unechoed {
        let returned = take_unechoed(entry, which);
        back.splice(0..0, std::iter::repeat_n(true, returned.len()));
        entry.queued.splice(0..0, returned);
    }
    let changed = back.contains(&true);
    if !changed || !entry.stopped {
        return (changed, Vec::new());
    }
    let (returned, kept): (Vec<_>, Vec<_>) = entry
        .queued
        .drain(..)
        .zip(back)
        .partition(|(_, back)| *back);
    entry.queued = kept.into_iter().map(|(m, _)| m).collect();
    let returned = returned.into_iter().map(|(m, _)| m).collect();
    (true, vec![Effect::Returned(returned)])
}

/// A Lead handoff can end the old process before the send's reply names its successor, so what
/// that send holds waits for the reply.
fn defer_hand_back(receipts: &mut HashMap<String, bool>, message: &QueuedMessage) -> bool {
    let Some(deferred) = message
        .client_message_id
        .as_ref()
        .and_then(|id| receipts.get_mut(id))
    else {
        return false;
    };
    *deferred = true;
    true
}

/// `returnUnechoed`: direct sends no echo will settle, their optimistic rows removed.
fn take_unechoed(entry: &mut SessionEntry, which: &HandBack) -> Vec<QueuedMessage> {
    let receipts = &mut entry.send_receipts;
    let (back, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.unechoed)
        .into_iter()
        .partition(|m| which.takes(m) && !defer_hand_back(receipts, m));
    entry.unechoed = kept;
    if back.is_empty() {
        return back;
    }
    let ids: HashSet<&str> = back
        .iter()
        .filter_map(|m| m.client_message_id.as_deref())
        .collect();
    entry.view.items.retain(|it| match &it.kind {
        ItemKind::User {
            client_message_id: Some(id),
            ..
        } => it.seq.is_some() || !ids.contains(id.as_str()),
        _ => true,
    });
    back.iter()
        .map(|m| QueuedMessage {
            undelivered: true,
            ..m.unsent()
        })
        .collect()
}

/// A successor Lead took the message: this session never will. No turn end is coming for what
/// waits behind it, so the queue moves on now.
pub fn forwarded(entry: &mut SessionEntry, id: &str, ctx: &Ctx) -> Vec<Effect> {
    entry.handed_over = true;
    entry.queued.retain(|m| !m.is(id));
    take_unechoed(entry, &HandBack::Declined(id.to_string()));
    entry.view.streaming = false;
    entry.flushing = false;
    stamp(entry, ctx.now);
    flush_queued_message(entry, ctx)
}

/// The log stores no attachments, and a live echo has no createdAt: the chip supplies both.
pub fn settle_delivered(entry: &mut SessionEntry, id: &str, now: f64) -> Option<QueuedMessage> {
    let at = entry.queued.iter().position(|m| m.is(id))?;
    let chip = entry.queued.remove(at);
    let shown = entry
        .view
        .items
        .iter_mut()
        .rev()
        .find_map(|it| match &mut it.kind {
            ItemKind::User {
                client_message_id: Some(c),
                attachments,
                created_at,
                ..
            } if c == id => Some((attachments, created_at)),
            _ => None,
        });
    if let Some((attachments, created_at)) = shown {
        if attachments.is_empty() {
            attachments.clone_from(&chip.attachments);
        }
        created_at.get_or_insert(now);
    }
    Some(chip)
}

fn settle_unechoed(entry: &mut SessionEntry, echoed: &HashSet<&str>) {
    entry.unechoed.retain(|m| {
        !m.client_message_id
            .as_deref()
            .is_some_and(|id| echoed.contains(id))
    });
}

/// A fold or pull can bring a delivered message's echo, or the process end that dropped it, in
/// without its live event.
pub fn settle_folded(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !entry.queued.iter().any(QueuedMessage::delivered) && entry.unechoed.is_empty() {
        return Vec::new();
    }
    let mut echoed = HashSet::new();
    let mut stored = HashSet::new();
    let mut ended = -1;
    for it in &entry.view.items {
        match &it.kind {
            ItemKind::User {
                client_message_id: Some(id),
                ..
            } if !id.is_empty() => {
                echoed.insert(id.clone());
                // A direct send's optimistic row carries its id too.
                if it.seq.is_some() {
                    stored.insert(id.clone());
                }
            }
            ItemKind::Exit { .. } | ItemKind::Relaunched { .. } => {
                if let Some(seq) = it.seq {
                    ended = ended.max(seq);
                }
            }
            _ => {}
        }
    }
    let sent: Vec<String> = entry
        .queued
        .iter()
        .filter_map(|m| m.client_message_id.clone())
        .filter(|id| echoed.contains(id))
        .collect();
    for id in &sent {
        settle_delivered(entry, id, ctx.now);
    }
    settle_unechoed(entry, &stored.iter().map(String::as_str).collect());
    let (returned, mut effects) = hand_back(entry, &HandBack::HeldBefore(ended), true);
    if returned {
        effects.extend(flush_queued_message(entry, ctx));
    }
    effects
}

// Claude, codex and OpenCode take a message in at their next step, as their own CLIs do.
// Another device's turn would refuse it as stale, and a starting session may have no harness yet.
fn steers_into(entry: &SessionEntry) -> bool {
    entry.harness.is_some()
        && entry.view.state != SessionState::Starting
        && entry.turn_author != TurnAuthor::Other
}

/// Mid-turn, waits for the turn's end unless `steer` hands it to the harness's next step.
pub fn send_message(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    steer: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    entry.stopped = false;
    if entry.link == Link::Attached && is_busy(&entry.view) {
        if steer && steers_into(entry) {
            return steer_message(entry, message, false, ctx);
        }
        entry.queued.push(message);
        return Vec::new();
    }
    // Senders that skip the composer's guard pull first.
    if entry.sync.as_ref().is_some_and(|s| !s.can_send()) {
        return defer_pulled(
            entry,
            message,
            Later::Deliver {
                front: false,
                steer,
                queued: false,
            },
            ctx,
        );
    }
    deliver_message(entry, message, false, steer, false, ctx)
}

pub fn deliver_message(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    front: bool,
    steer: bool,
    queued: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    // Resume before adding the optimistic item: a session another device drove meanwhile replays
    // those turns first, so they land above this prompt.
    if entry.link != Link::Attached && !entry.handed_over {
        entry.deferred.push(Deferred {
            message,
            how: Later::Deliver {
                front,
                steer,
                queued,
            },
            until: Until::Resumed,
        });
        return resume(entry, Fold::CatchUp);
    }
    // The resume attached mid-turn, or a pull showed one running: it would land inside that turn.
    // Working, not busy: a resumed log can re-show a dead process's ask, which must not block.
    if is_working(&entry.view) {
        if queued {
            entry.flushing = false;
        }
        if steer && steers_into(entry) {
            return steer_message(entry, message, front, ctx);
        }
        let at = if front { 0 } else { entry.queued.len() };
        entry.queued.insert(at, message);
        return Vec::new();
    }
    let id = (ctx.mint)();
    let base = SendBase {
        applied_seq: entry.applied_seq,
        streaming: entry.view.streaming,
        turn_author: entry.turn_author,
    };
    add_user_message(
        &mut entry.view,
        &message.text,
        None,
        message.attachments.clone(),
        Some(ctx.now),
        message.prompt_name.as_deref(),
        Some(&id),
    );
    let item_id = entry
        .view
        .items
        .last()
        .map(|it| it.id.clone())
        .unwrap_or_default();
    entry.unechoed.push(QueuedMessage {
        client_message_id: Some(id.clone()),
        held_after_seq: Some(entry.applied_seq),
        ..message.unsent()
    });
    entry.turn_author = TurnAuthor::Own;
    // Busy from here on, so this turn's end may flush the next queued message.
    entry.flushing = false;
    stamp(entry, ctx.now);
    vec![Effect::Send(Outgoing {
        client_message_id: id,
        message,
        base_rev: entry.sync.as_ref().map(|s| s.local_rev),
        how: SendHow::Direct {
            item_id,
            base,
            queued,
        },
    })]
}

/// Sent now; the harness takes it in at its next step, and its echo replaces the chip.
pub fn steer_message(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    front: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    if entry.sync.as_ref().is_some_and(|s| !s.can_send()) {
        return defer_pulled(entry, message, Later::Steer { front }, ctx);
    }
    send_steer(entry, message, front, ctx)
}

fn send_steer(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    front: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    let id = (ctx.mint)();
    let chip = QueuedMessage {
        client_message_id: Some(id.clone()),
        held_after_seq: Some(entry.applied_seq),
        ..message.clone()
    };
    let at = if front { 0 } else { entry.queued.len() };
    entry.queued.insert(at, chip);
    vec![Effect::Send(Outgoing {
        client_message_id: id,
        message,
        base_rev: entry.sync.as_ref().map(|s| s.local_rev),
        how: SendHow::Steer,
    })]
}

/// Hands the messages waiting on the turn's end to the harness's next step instead.
pub fn steer_queued(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !entry.queued.iter().any(|m| !m.delivered()) {
        return Vec::new();
    }
    if !is_busy(&entry.view) {
        return flush_queued_message(entry, ctx);
    }
    if !steers_into(entry) {
        return Vec::new();
    }
    let (waiting, chips): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(|m| !m.delivered());
    entry.queued = chips;
    waiting
        .into_iter()
        .flat_map(|m| steer_message(entry, m, false, ctx))
        .collect()
}

/// A send came back refused.
pub fn send_failed(
    entry: &mut SessionEntry,
    send: Outgoing,
    error: WireError,
    ctx: &Ctx,
) -> Vec<Effect> {
    let id = send.client_message_id;
    let mine = HandBack::Declined(id.clone());
    let not_found = error.code == "session_not_found";
    // No Lead took it over after all, so the next send resumes first again.
    entry.handed_over &= !not_found;
    let stale = error.stale_transcript;
    let mut effects = Vec::new();
    match send.how {
        SendHow::Direct {
            item_id,
            base,
            queued,
        } => {
            if not_found {
                let back = take_unechoed(entry, &mine);
                entry.queued.splice(0..0, back);
                unsent_turn(entry, base, ctx.self_id);
                stamp(entry, ctx.now);
                // The watch's reply that finds the session flushes it; asked now, not after its backoff.
                return vec![Effect::Watch];
            }
            entry.view.items.retain(|it| it.id != item_id);
            entry.unechoed.retain(|m| !m.is(&id));
            if stale.is_some() {
                unsent_turn(entry, base, ctx.self_id);
            }
            stamp(entry, ctx.now);
            if let Some(s) = stale {
                effects.extend(sync_input(
                    entry,
                    SyncInput::Stale {
                        rev: s.rev,
                        committed_rev: s.committed_rev,
                    },
                    ctx,
                ));
            }
            // A refused flush keeps its place; whatever closes the gap flushes again.
            if queued && stale.is_some() {
                entry.queued.insert(0, send.message);
                effects.extend(requeued(entry, ctx));
                return effects;
            }
            effects.push(Effect::Returned(vec![send.message]));
            effects.push(Effect::Failed(error));
        }
        SendHow::Steer => {
            // Kept for the turn's end: its flush pulls first, and resumes a harness not yet live.
            if stale.is_some() || not_found {
                if let Some(chip) = entry.queued.iter_mut().find(|m| m.is(&id)) {
                    chip.client_message_id = None;
                }
                if let Some(s) = stale {
                    effects.extend(sync_input(
                        entry,
                        SyncInput::Stale {
                            rev: s.rev,
                            committed_rev: s.committed_rev,
                        },
                        ctx,
                    ));
                }
                return effects;
            }
            entry.queued.retain(|m| !m.is(&id));
            effects.push(Effect::Returned(vec![send.message]));
            effects.push(Effect::Failed(error));
        }
    }
    effects
}

// A refused send never reached the harness, so the turn it opened locally never ran. But a log
// item applied meanwhile (the winner's message) opened a real one, which keeps running.
fn unsent_turn(entry: &mut SessionEntry, base: SendBase, self_id: Option<&str>) {
    if entry.applied_seq == base.applied_seq {
        entry.view.streaming = base.streaming;
        entry.turn_author = base.turn_author;
        return;
    }
    let last_user = entry.view.items.iter().rev().find_map(|it| match &it.kind {
        ItemKind::User { author, .. } => Some(author.as_ref()),
        _ => None,
    });
    entry.turn_author = last_user
        .and_then(|author| author_of(author, self_id))
        .unwrap_or_default();
}

pub fn flush_queued_message(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    // One flush per session: a pull's own trailing flush must not overtake the one waiting on it.
    if is_busy(&entry.view) || entry.flushing {
        return Vec::new();
    }
    let Some(at) = entry.queued.iter().position(|m| !m.delivered()) else {
        return Vec::new();
    };
    let next = entry.queued.remove(at);
    entry.flushing = true;
    // Another client's send is still in flight: sending now would only 409.
    if behind(entry) {
        return defer_pulled(
            entry,
            next,
            Later::Deliver {
                front: true,
                steer: false,
                queued: true,
            },
            ctx,
        );
    }
    deliver_message(entry, next, true, false, true, ctx)
}

fn behind(entry: &SessionEntry) -> bool {
    entry.sync.as_ref().is_some_and(SyncState::behind)
}

// A flush gave its message back: a pull that closed the gap meanwhile found nothing to send.
fn requeued(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    entry.flushing = false;
    if !behind(entry) {
        return flush_queued_message(entry, ctx);
    }
    // A refusal's commits are read now, since the user already sent; an in-flight send alone has nothing to read.
    match &entry.sync {
        Some(s) if s.committed_rev > s.local_rev => pull_now(entry, ctx),
        _ => Vec::new(),
    }
}

fn defer_pulled(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    how: Later,
    ctx: &Ctx,
) -> Vec<Effect> {
    entry.deferred.push(Deferred {
        message,
        how,
        until: Until::Pulled,
    });
    let mut effects = pull_now(entry, ctx);
    if entry.pull == Pull::Idle && !entry.reloading {
        effects.extend(resolve(entry, Until::Pulled, ctx));
    }
    effects
}

/// The sends waiting on `until`, now it came.
fn resolve(entry: &mut SessionEntry, until: Until, ctx: &Ctx) -> Vec<Effect> {
    let (due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.deferred)
        .into_iter()
        .partition(|d| d.until == until);
    entry.deferred = kept;
    let mut effects = Vec::new();
    for d in due {
        effects.extend(match d.how {
            Later::Deliver { queued: true, .. } if until == Until::Pulled && behind(entry) => {
                entry.queued.insert(0, d.message);
                requeued(entry, ctx)
            }
            Later::Deliver {
                front,
                steer,
                queued,
            } => deliver_message(entry, d.message, front, steer, queued, ctx),
            Later::Steer { front } => send_steer(entry, d.message, front, ctx),
        });
    }
    effects
}

/// The resume they waited on failed: a flush's message keeps its place, a send goes back.
fn abandon_resumed(entry: &mut SessionEntry) -> Vec<Effect> {
    let (due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.deferred)
        .into_iter()
        .partition(|d| d.until == Until::Resumed);
    entry.deferred = kept;
    let mut returned = Vec::new();
    for d in due {
        match d.how {
            Later::Deliver { queued: true, .. } => {
                entry.flushing = false;
                entry.queued.insert(0, d.message);
            }
            _ => returned.push(d.message),
        }
    }
    if returned.is_empty() {
        Vec::new()
    } else {
        vec![Effect::Returned(returned)]
    }
}

/// Pulls held and missed turns now; a pull or reload already running covers it.
pub fn pull_now(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if matches!(entry.pull, Pull::Running { .. }) || entry.reloading {
        return Vec::new();
    }
    let mut effects = sync_input(entry, SyncInput::Pull, ctx);
    effects.extend(unstick(entry, ctx));
    effects
}

// `fetching` with no read in flight ignores every `pull`; a pull ends it with `fetched`, `reset`
// or `fetchFailed`.
fn unstick(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    let fetching = entry.sync.as_ref().is_some_and(|s| s.fetching);
    if !fetching || matches!(entry.pull, Pull::Running { .. }) || entry.reloading {
        return Vec::new();
    }
    log::warn!(
        "{} was left syncing with no read in flight; pulling",
        entry.id
    );
    start_pull(entry, ctx)
}

fn start_pull(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if let Pull::Running { again, .. } = &mut entry.pull {
        *again = true;
        return Vec::new();
    }
    entry.pull = Pull::Running {
        again: false,
        device: None,
        first_seq: None,
    };
    pull_once(entry, ctx)
}

/// One pull: held items first, then pages from the cursor while the log is ahead (`pull_page`).
pub fn pull_once(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    let (applied, mut effects) = apply_held(entry, ctx);
    let device = applied
        .iter()
        .rev()
        .find_map(|a| {
            a.item
                .author
                .as_ref()
                .filter(|au| Some(au.client_id.as_str()) != ctx.self_id)
        })
        .map(|au| au.device.clone());
    let first = applied.iter().find_map(|a| a.item.seq);
    if let Pull::Running {
        device: d,
        first_seq,
        ..
    } = &mut entry.pull
    {
        *d = device;
        *first_seq = first;
    }
    let ahead = entry
        .sync
        .as_ref()
        .is_some_and(|s| s.local_rev < s.remote_rev || s.committed_rev > s.local_rev);
    if ahead {
        effects.push(Effect::ReadPage {
            cursor: entry.cursor,
        });
    } else {
        effects.extend(pull_finished(entry, None, ctx));
    }
    effects
}

/// One `list_session_turns` page. Neither merge checks seqs are contiguous, so the read pages
/// from the cursor, which every page moves, even one with nothing fresh.
pub fn pull_page(entry: &mut SessionEntry, page: SessionTurns, ctx: &Ctx) -> Vec<Effect> {
    let before = entry.applied_seq;
    let view = std::mem::replace(&mut entry.view, idle_view());
    let merged = merge_entries(view, before, &page.entries);
    entry.view = merged.view;
    if merged.reset {
        let mut effects = sync_input(entry, SyncInput::Reset, ctx);
        effects.extend(pull_ended(entry, ctx));
        return effects;
    }
    let opened = turn_openers(&page.entries, before, ctx.self_id);
    entry.applied_seq = merged.applied_seq;
    entry.cursor = page.next_cursor;
    if let Some(author) = opened.turn_author {
        entry.turn_author = author;
    }
    stamp(entry, ctx.now);
    let mut effects = Vec::new();
    // The stream's own exit will now be skipped as already applied.
    if is_terminal(entry.view.state) && entry.link == Link::Attached {
        effects.extend(end_stream(entry));
    }
    trim_held(entry, merged.applied_seq);
    if let Pull::Running {
        device, first_seq, ..
    } = &mut entry.pull
    {
        if opened.device.is_some() {
            *device = opened.device;
        }
        if first_seq.is_none() {
            *first_seq = merged.first_new_seq;
        }
    }
    if page.remaining == 0 {
        let revs = Revs {
            rev: page.rev,
            reset_rev: page.reset_rev,
        };
        effects.extend(pull_finished(entry, Some((revs, page.in_flight)), ctx));
    } else {
        effects.push(Effect::ReadPage {
            cursor: entry.cursor,
        });
    }
    effects
}

pub fn pull_failed(entry: &mut SessionEntry, error: WireError, ctx: &Ctx) -> Vec<Effect> {
    let input = if epoch_advanced(&error) {
        SyncInput::Reset
    } else if error.code == "session_not_found" {
        SyncInput::Gone
    } else {
        log::warn!(
            "pulling new turns into {} failed: {}",
            entry.id,
            error.message
        );
        SyncInput::FetchFailed
    };
    let mut effects = sync_input(entry, input, ctx);
    effects.extend(pull_ended(entry, ctx));
    effects
}

fn pull_finished(entry: &mut SessionEntry, fetched: Option<(Revs, u32)>, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = settle_folded(entry, ctx);
    let (device, first_seq) = match &entry.pull {
        Pull::Running {
            device, first_seq, ..
        } => (device.clone(), *first_seq),
        Pull::Idle => (None, None),
    };
    let sync = entry.sync.as_ref();
    let (revs, in_flight) = fetched.unwrap_or((
        Revs {
            rev: sync.map_or(0, |s| s.local_rev),
            reset_rev: sync.map_or(0, |s| s.reset_rev),
        },
        0,
    ));
    effects.extend(sync_input(
        entry,
        SyncInput::Fetched {
            rev: revs.rev,
            reset_rev: revs.reset_rev,
            in_flight,
            remaining: 0,
            device: device.clone(),
        },
        ctx,
    ));
    if let (Some(seq), Some(device)) = (first_seq, device) {
        entry.divider = Some(Divider { seq, device });
    }
    // Items that arrived during the read are still held; `fetched` cleared their flag.
    effects.extend(report_held(entry, ctx));
    effects.extend(pull_ended(entry, ctx));
    effects
}

// Asked for again while the slot was taken, e.g. by `fetched` seeing a commit land mid-read.
fn pull_ended(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if let Pull::Running { again: true, .. } = entry.pull {
        entry.pull = Pull::Running {
            again: false,
            device: None,
            first_seq: None,
        };
        return pull_once(entry, ctx);
    }
    entry.pull = Pull::Idle;
    resolve(entry, Until::Pulled, ctx)
}

/// `syncInput`: the transition, its effects, then the flush a settled sync owes.
pub fn sync_input(entry: &mut SessionEntry, input: SyncInput, ctx: &Ctx) -> Vec<Effect> {
    let flushes = matches!(input, SyncInput::Fetched { .. } | SyncInput::Polled { .. });
    let remote = matches!(input, SyncInput::Remote { .. });
    let draft = entry.draft;
    let sync = entry.sync.get_or_insert_with(|| SyncState::fresh(draft));
    let known = sync.remote_rev;
    let raw = transition(sync, input);
    let moved = sync.remote_rev > known && sync.remote_rev > sync.local_rev;
    let caught_up = remote && sync.remote_rev <= sync.local_rev;
    let flashed = sync.synced_with.clone();
    entry.held_at = moved.then_some(ctx.now).or(entry.held_at);
    let mut effects = Vec::new();
    for effect in raw {
        match effect {
            SyncEffect::Pull => effects.extend(start_pull(entry, ctx)),
            SyncEffect::Reload => effects.extend(start_reload(entry)),
            SyncEffect::Recheck => effects.push(Effect::Watch),
            SyncEffect::RetryIn(delay) => effects.push(Effect::RetryIn(delay)),
            SyncEffect::FlashSynced => {
                if let Some(device) = flashed.clone() {
                    effects.push(Effect::FlashSynced { device });
                }
            }
        }
    }
    if flushes || caught_up {
        effects.extend(unstick(entry, ctx));
        effects.extend(flush_queued_message(entry, ctx));
    }
    effects
}

// Absorbs the reload a poll repeats while one is pending.
fn start_reload(entry: &mut SessionEntry) -> Vec<Effect> {
    if entry.reloading {
        return Vec::new();
    }
    entry.reloading = true;
    vec![Effect::Reload]
}

/// `refreshSession` for a reload: the whole log, attached again if the server runs it.
pub fn reload(entry: &mut SessionEntry, live: bool) -> Vec<Effect> {
    resync(entry, live, false)
}

pub fn reload_failed(entry: &mut SessionEntry, error: WireError, ctx: &Ctx) -> Vec<Effect> {
    log::warn!(
        "reloading {} after a rewind failed: {}",
        entry.id,
        error.message
    );
    let mut effects = sync_input(entry, SyncInput::FetchFailed, ctx);
    entry.reloading = false;
    effects.extend(resolve(entry, Until::Pulled, ctx));
    effects
}

// Without a `loaded`, `fetching` would hold Send back for good.
fn finish_reload(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !entry.reloading {
        return Vec::new();
    }
    entry.reloading = false;
    let folded = !entry.sync.as_ref().is_some_and(|s| s.fetching)
        || matches!(entry.pull, Pull::Running { .. });
    let mut effects = if folded {
        Vec::new()
    } else {
        sync_input(entry, SyncInput::FetchFailed, ctx)
    };
    effects.extend(resolve(entry, Until::Pulled, ctx));
    effects
}

/// The stream ended with no `Exited`: the connection dropped, and a reconnect resyncs.
pub fn stream_lost(entry: &mut SessionEntry) {
    if entry.link == Link::Attached {
        entry.link = Link::Detached;
    }
}

/// A paced retry after a failed pull.
pub fn retry_due(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if entry.sync.is_none() {
        return Vec::new();
    }
    sync_input(entry, SyncInput::Pull, ctx)
}

pub fn unflash(entry: &mut SessionEntry, device: &str) {
    if let Some(sync) = entry
        .sync
        .as_mut()
        .filter(|s| s.synced_with.as_deref() == Some(device))
    {
        sync.synced_with = None;
    }
}

pub fn note_composer_input(entry: &mut SessionEntry, draft: &str, ctx: &Ctx) -> Vec<Effect> {
    let drafting = !draft.trim().is_empty();
    entry.draft = drafting;
    match &entry.sync {
        Some(s) if s.draft != drafting => {
            sync_input(entry, SyncInput::Composer { draft: drafting }, ctx)
        }
        _ => Vec::new(),
    }
}

pub fn cancel_queued_message(entry: &mut SessionEntry, index: usize) -> Vec<Effect> {
    let Some(chip) = entry.queued.get(index) else {
        return Vec::new();
    };
    match &chip.client_message_id {
        // Taken in already, or a server that predates withdrawing: its echo clears the chip.
        Some(id) => vec![Effect::Cancel {
            client_message_id: id.clone(),
        }],
        None => {
            entry.queued.remove(index);
            Vec::new()
        }
    }
}

pub fn cancelled(entry: &mut SessionEntry, id: &str, withdrawn: bool) {
    if withdrawn {
        entry.queued.retain(|m| !m.is(id));
    }
}

pub fn respond_permission(
    entry: &mut SessionEntry,
    request_id: &str,
    allow: bool,
    message: Option<String>,
    ctx: &Ctx,
) -> Vec<Effect> {
    let before = Box::new(entry.view.clone());
    let decision = if allow {
        PermissionDecision::Allow
    } else {
        PermissionDecision::Deny
    };
    resolve_permission(&mut entry.view, request_id, decision);
    stamp(entry, ctx.now);
    if entry.link != Link::Attached {
        return resume(entry, Fold::CatchUp);
    }
    vec![Effect::Respond {
        request_id: request_id.to_string(),
        allow,
        message,
        undo: Undo {
            before,
            answered: Box::new(entry.view.clone()),
        },
    }]
}

pub fn answer_question(
    entry: &mut SessionEntry,
    request_id: &str,
    answers: QuestionAnswers,
    ctx: &Ctx,
) -> Vec<Effect> {
    let before = Box::new(entry.view.clone());
    resolve_question(&mut entry.view, request_id);
    stamp(entry, ctx.now);
    if entry.link != Link::Attached {
        return resume(entry, Fold::CatchUp);
    }
    vec![Effect::Answer {
        request_id: request_id.to_string(),
        answers,
        undo: Undo {
            before,
            answered: Box::new(entry.view.clone()),
        },
    }]
}

/// The ask closes before the answer is sent; one the server never got must stay answerable.
pub fn reopen_ask(entry: &mut SessionEntry, undo: Undo, ctx: &Ctx) {
    if entry.view == *undo.answered {
        entry.view = *undo.before;
        stamp(entry, ctx.now);
    }
}

/// "Allow for this agent": parallel calls to the same tool already waiting are answered too.
pub fn allow_for_session(
    entry: &mut SessionEntry,
    request_id: &str,
    tool_name: &str,
    ctx: &Ctx,
) -> Vec<Effect> {
    if !entry.auto_allow.iter().any(|t| t == tool_name) {
        entry.auto_allow.push(tool_name.to_string());
    }
    let siblings: Vec<String> = open_permission_request_ids(entry, Some(tool_name))
        .into_iter()
        .filter(|id| id != request_id)
        .collect();
    let mut effects = respond_permission(entry, request_id, true, None, ctx);
    if entry.link != Link::Attached {
        return effects;
    }
    for id in siblings {
        effects.extend(respond_permission(entry, &id, true, None, ctx));
    }
    effects
}

pub fn is_auto_allowed(entry: &SessionEntry, tool_name: &str) -> bool {
    entry.auto_allow.iter().any(|t| t == tool_name)
}

fn open_permission_request_ids(entry: &SessionEntry, tool: Option<&str>) -> Vec<String> {
    let mut ids: Vec<String> = entry
        .view
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Permission {
                request_id,
                tool_name,
                decision: None,
                ..
            } if tool.is_none_or(|t| t == tool_name) => Some(request_id.clone()),
            _ => None,
        })
        .collect();
    if let Some(p) = &entry.view.pending_permission {
        if !ids.contains(&p.request_id) && tool.is_none_or(|t| t == p.tool_name) {
            ids.push(p.request_id.clone());
        }
    }
    ids
}

pub fn interrupt_session(_entry: &mut SessionEntry) -> Vec<Effect> {
    vec![Effect::Interrupt {
        declines: Vec::new(),
        check: false,
    }]
}

/// Stop: queued messages go back to the composer, withdrawn first, or claude starts them as the
/// interrupt lands; a turn still working after `STOP_ESCALATION` is killed.
pub fn stop_session(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if entry.link != Link::Attached {
        return Vec::new();
    }
    entry.stopped = true;
    let mut effects = Vec::new();
    let (ours, held): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(|m| !m.delivered());
    entry.queued = held;
    if !ours.is_empty() {
        effects.push(Effect::Returned(ours));
    }
    let ids: Vec<String> = entry
        .queued
        .iter()
        .filter_map(|m| m.client_message_id.clone())
        .collect();
    if ids.is_empty() {
        effects.extend(stop_interrupt(entry, ctx));
    } else {
        effects.push(Effect::Withdraw {
            client_message_ids: ids,
        });
    }
    effects
}

/// The chips the harness gave back before Stop interrupts it.
pub fn withdrawn(entry: &mut SessionEntry, taken: &[String], ctx: &Ctx) -> Vec<Effect> {
    let (returned, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(|m| {
            m.client_message_id
                .as_ref()
                .is_some_and(|id| taken.contains(id))
        });
    entry.queued = kept;
    let mut effects = Vec::new();
    if !returned.is_empty() {
        effects.push(Effect::Returned(returned));
    }
    effects.extend(stop_interrupt(entry, ctx));
    effects
}

fn stop_interrupt(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    let mut declines = Vec::new();
    if is_busy(&entry.view) && !is_working(&entry.view) {
        let question = entry
            .view
            .pending_question
            .as_ref()
            .map(|q| q.request_id.clone());
        let permissions = open_permission_request_ids(entry, None);
        cancel_pending_prompts(&mut entry.view);
        entry.view.streaming = false;
        entry.view.state = parked_state(&entry.view);
        stamp(entry, ctx.now);
        // OpenCode's abort cancels its asks itself; declining first would end the turn as completed.
        if entry.harness != Some(Harness::Opencode) {
            declines = match question {
                Some(id) => vec![Decline::Question(id)],
                None => permissions.into_iter().map(Decline::Permission).collect(),
            };
        }
    }
    vec![Effect::Interrupt {
        declines,
        check: true,
    }]
}

/// `STOP_ESCALATION` after Stop's interrupt.
pub fn stop_check(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !is_working(&entry.view) {
        return Vec::new();
    }
    log::info!("{} did not stop after an interrupt; killing it", entry.id);
    end(entry, ctx, true)
}

pub fn kill_session(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    end(entry, ctx, false)
}

fn end(entry: &mut SessionEntry, ctx: &Ctx, for_stop: bool) -> Vec<Effect> {
    if entry.link == Link::Attached {
        return vec![Effect::Kill { for_stop }];
    }
    reduce_event(
        &mut entry.view,
        &SessionEvent::Exited {
            outcome: ExitOutcome::Killed,
            code: None,
            stderr_tail: String::new(),
        },
        None,
    );
    entry.live = false;
    stamp(entry, ctx.now);
    Vec::new()
}

/// `onRevised`: another client's turn moved the session's rev.
pub fn revised(
    entry: &mut SessionEntry,
    rev: u64,
    turns: &[RevisedTurn],
    author: Option<&ClientRef>,
    working: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    let mut kinds = Vec::new();
    for turn in turns {
        if !kinds.contains(&turn.kind) {
            kinds.push(turn.kind);
        }
    }
    let author = attributed(author);
    let input = SyncInput::Remote {
        rev,
        turns: if kinds.is_empty() {
            Vec::new()
        } else {
            vec![PendingTurn { rev, kinds }]
        },
        device: author.map(|a| a.device.clone()),
        working,
        // A turnless revision must not clear what the held buffer reported.
        flushable: !entry.held.is_empty() && held_summary(&entry.held).flushable,
        attached: entry.link != Link::Detached,
        // An unattributed turn (a restart's wake, an agent's message) applies live like this
        // desktop's own (`route`), so it is never another device's to pull.
        own: author.is_none_or(|a| Some(a.client_id.as_str()) == ctx.self_id),
    };
    let mut effects = sync_input(entry, input, ctx);
    if !working {
        effects.extend(catch_up_ended(entry, ctx));
    }
    effects
}

// An ended view has no composer to guard or strip to pull from, so it reads a turn once it
// ends, never half of one.
fn catch_up_ended(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !is_terminal(entry.view.state) || entry.link != Link::Detached {
        return Vec::new();
    }
    match &entry.sync {
        Some(s) if s.committed_rev > s.local_rev => pull_now(entry, ctx),
        _ => Vec::new(),
    }
}

/// `SessionLifecycle` on a sync server: off the stream only the lifecycle names an exit.
pub fn lifecycle(entry: &mut SessionEntry, state: SessionState, ctx: &Ctx) -> Vec<Effect> {
    if !is_terminal(state) || entry.link != Link::Detached {
        return Vec::new();
    }
    match &entry.sync {
        Some(s) if s.committed_rev > s.local_rev => pull_now(entry, ctx),
        _ => Vec::new(),
    }
}

/// `onReset`: another client rewound the session.
pub fn reset(entry: &mut SessionEntry, rev: u64, ctx: &Ctx) -> Vec<Effect> {
    if rev > entry.sync.as_ref().map_or(0, |s| s.reset_rev) {
        sync_input(entry, SyncInput::Reset, ctx)
    } else {
        Vec::new()
    }
}

/// One `watch_sessions` reply for this session.
pub fn polled(entry: &mut SessionEntry, reply: &SessionRev, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = sync_input(
        entry,
        SyncInput::Polled {
            rev: reply.rev,
            reset_rev: reply.reset_rev,
            in_flight: reply.in_flight,
            working: reply.working,
        },
        ctx,
    );
    // A running turn is read once it ends; an exit leaves the session not working.
    if !reply.working {
        effects.extend(catch_up_ended(entry, ctx));
    }
    effects
}

/// A watched session the server no longer has was deleted.
pub fn gone(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    sync_input(entry, SyncInput::Gone, ctx)
}

/// `openAuthPrompt`: the auth prompt nothing has answered yet, with no message since and no turn
/// running. A relaunch answers it only when it had nothing to resend (a goal's prompt).
pub fn open_auth_prompt(view: &SessionView) -> Option<&str> {
    if is_busy(view) {
        return None;
    }
    let mut relaunched = false;
    for it in view.items.iter().rev() {
        match &it.kind {
            ItemKind::User { .. } => return None,
            ItemKind::Relaunched { .. } => relaunched = true,
            ItemKind::Assistant {
                auth_required: true,
                ..
            } => {
                let goal = relaunched
                    && message_stopped_by_auth(&view.items)
                        .is_some_and(|m| m.prompt_name.as_deref() == Some(GOAL_PROMPT));
                return (!goal).then_some(it.id.as_str());
            }
            ItemKind::Exit {
                outcome: ExitOutcome::Crashed | ExitOutcome::SpawnFailed,
                stderr_tail,
                ..
            } if is_auth_exit(stderr_tail) => {
                return is_terminal(view.state).then_some(it.id.as_str());
            }
            _ => {}
        }
    }
    None
}

/// `messageStoppedByAuth`: the message the open auth prompt stopped.
pub fn message_stopped_by_auth(items: &[TranscriptItem]) -> Option<QueuedMessage> {
    let mut prompted = false;
    for it in items.iter().rev() {
        match &it.kind {
            ItemKind::Assistant {
                auth_required: true,
                ..
            } => prompted = true,
            ItemKind::User {
                text,
                attachments,
                prompt_name,
                ..
            } => {
                return prompted.then(|| {
                    QueuedMessage::new(text.clone(), attachments.clone(), prompt_name.clone())
                })
            }
            _ => {}
        }
    }
    None
}

/// `retryAfterSignIn`: relaunch so the harness reads the new login, then resend what the prompt
/// stopped; a goal sends its own next prompt.
pub fn retry_auth(entry: &mut SessionEntry) -> Vec<Effect> {
    if entry.link == Link::Resuming || open_auth_prompt(&entry.view).is_none() {
        return Vec::new();
    }
    let resend = message_stopped_by_auth(&entry.view.items)
        .filter(|m| m.prompt_name.as_deref() != Some(GOAL_PROMPT));
    restart(entry, Relaunch::default(), resend)
}

/// `restartSession`: a fresh harness on a fresh stream; `restarted` takes it from there.
fn restart(
    entry: &mut SessionEntry,
    relaunch: Relaunch,
    resend: Option<QueuedMessage>,
) -> Vec<Effect> {
    // Its exit would land on the restarted view.
    let detach = (entry.link == Link::Attached).then_some(Effect::Detach);
    entry.link = Link::Resuming;
    entry.live = true;
    entry.auto_allow.clear();
    entry.view.state = SessionState::Starting;
    detach
        .into_iter()
        .chain([Effect::Restart { relaunch, resend }])
        .collect()
}

/// The rest of `restartSession`: the old harness's turn and asks ended with it.
pub fn restarted(
    entry: &mut SessionEntry,
    attach: Attached,
    replayed: Vec<SessionFrame>,
    ctx: &Ctx,
) -> Vec<Effect> {
    cancel_pending_prompts(&mut entry.view);
    entry.view.streaming = false;
    attached(entry, attach, replayed, ctx)
}

/// `applyPermissionMode`: the entry takes the mode at once; a live claude switches in place and
/// any other harness relaunches on it.
pub fn apply_permission_mode(
    entry: &mut SessionEntry,
    mode: PermissionMode,
    in_place: bool,
) -> Vec<Effect> {
    if entry.permission_mode == Some(mode) {
        return Vec::new();
    }
    entry.permission_mode = Some(mode);
    entry.auto_allow.clear();
    match (entry.link, in_place) {
        (Link::Attached, true) => vec![Effect::SetPermissionMode(mode)],
        (Link::Attached, false) => restart(entry, Relaunch::default(), None),
        (Link::Resuming, true) => owe(entry, Owed::Mode),
        (Link::Resuming, false) => owe(entry, Owed::Relaunch(Relaunch::default())),
        (Link::Detached, _) => Vec::new(),
    }
}

/// `applyModel`: a live harness relaunches on the model, in `mode`; one coming up, once it is.
pub fn apply_model(
    entry: &mut SessionEntry,
    model: String,
    effort: Option<String>,
    mode: Option<PermissionMode>,
) -> Vec<Effect> {
    if entry.link == Link::Detached {
        return vec![Effect::SetModel { model, effort }];
    }
    entry.permission_mode = mode;
    let relaunch = Relaunch {
        model: Some(model),
        effort,
    };
    match entry.link {
        Link::Resuming => owe(entry, Owed::Relaunch(relaunch)),
        _ => restart(entry, relaunch, None),
    }
}

/// The opening stream would bring the harness up without the pick: it waits for that stream. A
/// relaunch carries the entry's mode, so it covers a switch in place, and one with no model keeps
/// the held model and effort.
fn owe(entry: &mut SessionEntry, owed: Owed) -> Vec<Effect> {
    entry.owed = match (entry.owed.take(), owed) {
        (
            Some(held @ Owed::Relaunch(_)),
            Owed::Mode | Owed::Relaunch(Relaunch { model: None, .. }),
        ) => Some(held),
        (_, owed) => Some(owed),
    };
    Vec::new()
}

/// The stream landed or failed: the pick goes to the harness now up, or to the next launch, the
/// row taking a model and the entry keeping its mode.
fn settle_owed(entry: &mut SessionEntry) -> Vec<Effect> {
    let up = entry.link == Link::Attached;
    match entry.owed.take() {
        Some(Owed::Relaunch(relaunch)) if up => restart(entry, relaunch, None),
        Some(Owed::Mode) if up => (entry.permission_mode)
            .map(Effect::SetPermissionMode)
            .into_iter()
            .collect(),
        Some(Owed::Relaunch(Relaunch { model, effort })) => model
            .map(|model| Effect::SetModel { model, effort })
            .into_iter()
            .collect(),
        Some(Owed::Mode) | None => Vec::new(),
    }
}

/// `userTurnOrdinal`: which user message `item_id` is, from 1; 0 when it is none.
pub fn user_turn(items: &[TranscriptItem], item_id: &str) -> u32 {
    items
        .iter()
        .filter(|it| matches!(it.kind, ItemKind::User { .. }))
        .position(|it| it.id == item_id)
        .map_or(0, |i| i as u32 + 1)
}

/// `rewindToMessage` up to its call. The old stream goes first: a live rewind keeps it attached,
/// and its seq-less deltas would land twice.
pub fn rewind(entry: &mut SessionEntry, user_turn: u32, ctx: &Ctx) -> Vec<Effect> {
    let effects = (entry.link == Link::Attached)
        .then_some(Effect::Detach)
        .into_iter()
        .chain([Effect::Rewind { user_turn }])
        .collect();
    entry.link = Link::Resuming;
    entry.reloading = true;
    entry.live = false;
    entry.view.state = SessionState::Starting;
    stamp(entry, ctx.now);
    effects
}

/// The rest of `rewindToMessage`: the view cut before the rewound message, then the new
/// stream's frames, which open with the `Rewound` boundary and its reload.
pub fn rewound(
    entry: &mut SessionEntry,
    user_turn: u32,
    live_rewound: bool,
    replayed: Vec<SessionFrame>,
    ctx: &Ctx,
) -> Vec<Effect> {
    let cut = (entry.view.items.iter().enumerate())
        .filter(|(_, it)| matches!(it.kind, ItemKind::User { .. }))
        .nth((user_turn as usize).saturating_sub(1))
        .map_or(entry.view.items.len(), |(i, _)| i);
    entry.view.items.truncate(cut);
    entry.applied_seq = (entry.view.items.iter().rev())
        .find_map(|it| it.seq)
        .unwrap_or(-1);
    // Only a live rewind keeps the harness its session grants were for.
    if !live_rewound {
        entry.auto_allow.clear();
    }
    entry.held.clear();
    entry.reloading = false;
    entry.link = Link::Attached;
    entry.live = true;
    entry.view.streaming = false;
    entry.view.state = SessionState::Running;
    entry.view.pending_permission = None;
    entry.view.pending_question = None;
    entry.view.queued_questions.clear();
    entry.queued.clear();
    // An unechoed send whose row the cut took would be handed back and sent again.
    let kept: HashSet<String> = (entry.view.items.iter())
        .filter_map(|it| match &it.kind {
            ItemKind::User {
                client_message_id: Some(id),
                ..
            } => Some(id.clone()),
            _ => None,
        })
        .collect();
    entry.unechoed.retain(|m| {
        m.client_message_id
            .as_ref()
            .is_some_and(|id| kept.contains(id))
    });
    stamp(entry, ctx.now);
    let mut effects: Vec<Effect> = replayed
        .into_iter()
        .flat_map(|frame| dispatch(entry, frame, ctx))
        .collect();
    effects.extend(settle_owed(entry));
    // As in `attached`: a relaunch for a pick made meanwhile keeps the sends waiting.
    if entry.link != Link::Resuming {
        effects.extend(resolve(entry, Until::Resumed, ctx));
    }
    effects
}

/// The usable logins a harness's sign-in check found: claude's or codex's one, OpenCode's providers.
pub type Logins = std::collections::BTreeSet<String>;

/// `signedInSinceCard` keyed on the check's outcome, since GPUI has no settings to count sign-ins:
/// one retry per login gained while a card shows. The first check sets the baseline, so a card
/// shown already signed in (a rejected key) waits for Retry, and a retry that fails again opens
/// a new card on that baseline instead of looping.
#[derive(Debug, Default)]
pub struct AuthWatch {
    seen: Option<(String, Logins)>,
}

impl AuthWatch {
    /// The logins the last check under the open card found.
    pub fn seen(&self) -> Option<&Logins> {
        self.seen.as_ref().map(|(_, logins)| logins)
    }

    pub fn checked(&mut self, entry: &mut SessionEntry, logins: Logins) -> Vec<Effect> {
        let Some(card) = open_auth_prompt(&entry.view).map(str::to_string) else {
            self.seen = None;
            return Vec::new();
        };
        let gained = match &self.seen {
            Some((seen, before)) if *seen == card => !logins.is_subset(before),
            _ => false,
        };
        self.seen = Some((card, logins));
        if gained {
            retry_auth(entry)
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A session restored from `events`, logged a second apart from 1000 ms.
    pub(crate) fn restored(events: Vec<SessionEvent>, live: bool) -> SessionEntry {
        let mint = || "send".to_string();
        let ctx = Ctx {
            now: 60_000.0,
            self_id: None,
            mint: &mint,
        };
        let meta = Meta {
            id: "s".into(),
            workstream_id: "main".into(),
            stage: Stage::General,
            permission_mode: None,
            unsent: Unsent::default(),
        };
        let entries = (events.into_iter().enumerate())
            .map(|(i, event)| SessionLogEntry {
                seq: i as i64,
                kind: event.kind().into(),
                created_at: (i + 1) as f64 * 1_000.,
                event,
            })
            .collect();
        let read = Read {
            entries,
            cursor: LogCursor::Empty,
            revs: None,
            open: None,
        };
        restore(meta, &read, live, &ctx).0
    }

    fn sends(effects: &[Effect]) -> Vec<(&str, &str)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Send(send) => {
                    Some((send.client_message_id.as_str(), send.message.text.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_message_queued_while_the_lead_changes_follows_without_resuming_the_old_one() {
        let minted = std::cell::Cell::new(0);
        let mint = || {
            minted.set(minted.get() + 1);
            format!("send-{}", minted.get())
        };
        let ctx = Ctx {
            now: 0.0,
            self_id: None,
            mint: &mint,
        };
        let meta = Meta {
            id: "claude-lead".into(),
            workstream_id: "main".into(),
            stage: Stage::General,
            permission_mode: None,
            unsent: Unsent::default(),
        };
        let read = Read {
            entries: Vec::new(),
            cursor: LogCursor::Empty,
            revs: None,
            open: None,
        };
        let (mut entry, _) = restore(meta, &read, false, &ctx);
        entry.link = Link::Attached;
        let message = |text: &str| QueuedMessage::new(text.into(), Vec::new(), None);
        let first = deliver_message(&mut entry, message("A"), false, false, false, &ctx);
        assert_eq!(sends(&first), [("send-1", "A")]);
        assert!(deliver_message(&mut entry, message("B"), false, false, false, &ctx).is_empty());

        // The old process is gone by the time the successor answers.
        entry.link = Link::Detached;
        let next = forwarded(&mut entry, "send-1", &ctx);

        assert_eq!(sends(&next), [("send-2", "B")]);
        assert!(entry.queued.is_empty());
        assert!(forwarded(&mut entry, "send-2", &ctx).is_empty());
        assert!(!is_busy(&entry.view));
    }
}
