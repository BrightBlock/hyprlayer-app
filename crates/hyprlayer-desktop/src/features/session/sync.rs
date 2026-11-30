//! Port of `transcriptSync.ts`: the sync state machine, how a stream item routes, and who opened
//! a turn. GPUI-free.

use std::collections::BTreeMap;
use std::time::Duration;

use hyprlayer_core::models::{ClientRef, SessionLogEntry, SessionStreamItem, TurnKind};
use hyprlayer_core::SessionEvent;
use serde::Serialize;

/// Only this client reads it, so it is not core vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncPhase {
    InSync,
    Behind,
    Syncing,
    Guard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTurn {
    pub rev: u64,
    pub kinds: Vec<TurnKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub attempt: usize,
    pub delay: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub local_rev: u64,
    /// Highest committed rev any source reported.
    pub committed_rev: u64,
    /// What this view must reach: committed revs plus other clients' sends in flight.
    pub remote_rev: u64,
    /// `reset_rev` of the last full load; a higher one means a missed rewind.
    pub reset_rev: u64,
    pub phase: SyncPhase,
    pub pending_turns: Vec<PendingTurn>,
    pub author_device: Option<String>,
    pub working_device: Option<String>,
    /// Held items can apply: they include a commit or end where the turn waits.
    pub flushable: bool,
    pub draft: bool,
    pub fetching: bool,
    pub retry: Option<Retry>,
    pub synced_with: Option<String>,
    pub gone: bool,
}

impl SyncState {
    pub fn fresh(draft: bool) -> Self {
        Self {
            local_rev: 0,
            committed_rev: 0,
            remote_rev: 0,
            reset_rev: 0,
            phase: SyncPhase::InSync,
            pending_turns: Vec::new(),
            author_device: None,
            working_device: None,
            flushable: false,
            draft,
            fetching: false,
            retry: None,
            synced_with: None,
            gone: false,
        }
    }

    pub fn can_send(&self) -> bool {
        self.phase == SyncPhase::InSync
    }

    pub fn behind(&self) -> bool {
        self.remote_rev > self.local_rev
    }

    pub fn device_label(&self) -> &str {
        self.author_device
            .as_deref()
            .filter(|d| !d.is_empty())
            .or(self.working_device.as_deref().filter(|d| !d.is_empty()))
            .unwrap_or("another device")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyncInput {
    Loaded {
        rev: u64,
        reset_rev: u64,
    },
    Applied {
        rev: u64,
    },
    Remote {
        rev: u64,
        turns: Vec<PendingTurn>,
        device: Option<String>,
        working: bool,
        flushable: bool,
        attached: bool,
        own: bool,
    },
    Polled {
        rev: u64,
        reset_rev: u64,
        in_flight: u32,
        working: bool,
    },
    Composer {
        draft: bool,
    },
    Pull,
    Fetched {
        rev: u64,
        reset_rev: u64,
        in_flight: u32,
        remaining: u32,
        device: Option<String>,
    },
    FetchFailed,
    Stale {
        rev: u64,
        committed_rev: u64,
    },
    Reset,
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncEffect {
    Pull,
    Reload,
    Recheck,
    RetryIn(Duration),
    FlashSynced,
}

pub const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

pub fn transition(state: &mut SyncState, input: SyncInput) -> Vec<SyncEffect> {
    let mut effects = Vec::new();
    if state.gone && !matches!(input, SyncInput::Loaded { .. }) {
        return effects;
    }
    match input {
        SyncInput::Loaded { rev, reset_rev } => {
            state.committed_rev = state.committed_rev.max(rev);
            state.local_rev = rev;
            state.remote_rev = rev.max(state.committed_rev);
            state.reset_rev = reset_rev;
            state.pending_turns.retain(|t| t.rev > rev);
            state.flushable = false;
            state.fetching = false;
            state.retry = None;
            state.gone = false;
        }
        SyncInput::Applied { rev } => {
            state.local_rev = state.local_rev.max(rev);
            state.committed_rev = state.committed_rev.max(rev);
            state.remote_rev = state.remote_rev.max(state.local_rev);
            let local = state.local_rev;
            state.pending_turns.retain(|t| t.rev > local);
        }
        SyncInput::Remote {
            rev,
            turns,
            device,
            working,
            flushable,
            attached,
            own,
        } => {
            state.committed_rev = state.committed_rev.max(rev);
            if own {
                state.working_device = None;
                // The view already shows its own turns; a detached one reads them without any cue.
                if !attached && !state.fetching {
                    effects.push(SyncEffect::Pull);
                }
                recheck_if_released(state, &turns, &mut effects);
                return effects;
            }
            state.working_device = if working {
                device.clone().or(state.working_device.take())
            } else {
                None
            };
            state.flushable = flushable;
            if !attached {
                state.remote_rev = state.remote_rev.max(rev);
                let local = state.local_rev;
                let opens = flushable || turns.iter().any(|t| t.rev > local);
                merge_turns(&mut state.pending_turns, &turns, local);
                if let Some(device) = device.filter(|d| opens && !d.is_empty()) {
                    state.author_device = Some(device);
                }
            }
            recheck_if_released(state, &turns, &mut effects);
        }
        SyncInput::Polled {
            rev,
            reset_rev,
            in_flight,
            working,
        } => {
            authoritative(state, rev, in_flight);
            if !working {
                state.working_device = None;
            }
            reload_if_reset(state, reset_rev, &mut effects);
        }
        SyncInput::Composer { draft } => state.draft = draft,
        SyncInput::Pull => {
            if state.fetching {
                return effects;
            }
            effects.push(SyncEffect::Pull);
            state.fetching = true;
        }
        SyncInput::Fetched {
            rev,
            reset_rev,
            in_flight,
            remaining,
            device,
        } => {
            let had_pending = !state.pending_turns.is_empty();
            state.fetching = false;
            state.retry = None;
            state.flushable = false;
            // Only a final page's rev matches the rows read.
            if remaining == 0 {
                state.local_rev = state.local_rev.max(rev);
                authoritative(state, rev, in_flight);
                let local = state.local_rev;
                state.pending_turns.retain(|t| t.rev > local);
                reload_if_reset(state, reset_rev, &mut effects);
            }
            if !state.fetching && (remaining > 0 || state.committed_rev > state.local_rev) {
                effects.push(SyncEffect::Pull);
                state.fetching = true;
            } else if !state.fetching && state.local_rev >= state.remote_rev {
                let device =
                    device.or_else(|| had_pending.then(|| state.author_device.clone()).flatten());
                if let Some(device) = device.filter(|d| !d.is_empty()) {
                    state.synced_with = Some(device);
                    effects.push(SyncEffect::FlashSynced);
                }
            }
        }
        SyncInput::FetchFailed => {
            let attempt = state.retry.map_or(0, |r| r.attempt) + 1;
            let delay = RETRY_DELAYS[attempt.min(RETRY_DELAYS.len()) - 1];
            effects.push(SyncEffect::RetryIn(delay));
            state.fetching = false;
            state.retry = Some(Retry { attempt, delay });
        }
        SyncInput::Stale { rev, committed_rev } => {
            state.committed_rev = state.committed_rev.max(committed_rev);
            state.remote_rev = state.remote_rev.max(rev);
        }
        SyncInput::Reset => {
            effects.push(SyncEffect::Reload);
            state.fetching = true;
        }
        SyncInput::Gone => {
            state.gone = true;
            state.phase = SyncPhase::InSync;
            state.remote_rev = state.local_rev;
            state.pending_turns.clear();
            state.flushable = false;
            state.fetching = false;
            state.retry = None;
            state.working_device = None;
            return effects;
        }
    }
    settle(state);
    effects
}

/// Another device's turns only ever apply on a pull the user asks for.
pub fn settle(state: &mut SyncState) {
    // Held items with no new revision (a turn end, a prompt) still wait on a pull.
    let pending = state.remote_rev > state.local_rev || state.flushable;
    state.phase = if state.fetching {
        SyncPhase::Syncing
    } else if state.draft && pending {
        SyncPhase::Guard
    } else if pending {
        SyncPhase::Behind
    } else {
        SyncPhase::InSync
    };
}

fn authoritative(state: &mut SyncState, rev: u64, in_flight: u32) {
    state.committed_rev = state.committed_rev.max(rev);
    state.remote_rev = state
        .local_rev
        .max(state.committed_rev)
        .max(rev + u64::from(in_flight));
}

fn reload_if_reset(state: &mut SyncState, reset_rev: u64, effects: &mut Vec<SyncEffect>) {
    if reset_rev <= state.reset_rev {
        return;
    }
    effects.push(SyncEffect::Reload);
    state.fetching = true;
}

// A turnless revision while a send is counted means that send ended without a commit.
fn recheck_if_released(state: &SyncState, turns: &[PendingTurn], effects: &mut Vec<SyncEffect>) {
    if turns.is_empty() && state.remote_rev > state.committed_rev {
        effects.push(SyncEffect::Recheck);
    }
}

// Held summaries re-report the whole buffer, so a rev seen again replaces its entry.
fn merge_turns(current: &mut Vec<PendingTurn>, incoming: &[PendingTurn], local_rev: u64) {
    let mut by_rev: BTreeMap<u64, PendingTurn> = current.drain(..).map(|t| (t.rev, t)).collect();
    for turn in incoming.iter().filter(|t| t.rev > local_rev) {
        by_rev.insert(turn.rev, turn.clone());
    }
    current.extend(by_rev.into_values());
}

/// An item that arrived while another device's turn waited on a pull.
#[derive(Debug, Clone, PartialEq)]
pub struct Arrival {
    pub item: SessionStreamItem,
    /// Stamped only on the items that get held.
    pub received_at: f64,
}

/// TS's `TurnAuthor`; `Unattributed` is its `null`: the app's own unattributed turns and agents'.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnAuthor {
    #[default]
    Unattributed,
    Own,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Apply,
    Hold,
    Drop,
    Skip,
    Flush,
    Reset,
}

pub struct RouteContext<'a> {
    pub self_id: Option<&'a str>,
    pub applied_seq: i64,
    pub held: usize,
    pub own_turn_streaming: bool,
}

/// An agent's turn reads as unattributed, so it applies live and its asks notify like the app's own.
pub fn attributed(author: Option<&ClientRef>) -> Option<&ClientRef> {
    author.filter(|a| !a.is_agent())
}

fn is_foreign(author: Option<&ClientRef>, self_id: Option<&str>) -> bool {
    attributed(author).is_some_and(|a| Some(a.client_id.as_str()) != self_id)
}

fn is_own(author: Option<&ClientRef>, self_id: Option<&str>) -> bool {
    attributed(author).is_some_and(|a| Some(a.client_id.as_str()) == self_id)
}

pub fn author_of(author: Option<&ClientRef>, self_id: Option<&str>) -> Option<TurnAuthor> {
    attributed(author).map(|a| {
        if Some(a.client_id.as_str()) == self_id {
            TurnAuthor::Own
        } else {
            TurnAuthor::Other
        }
    })
}

pub fn route(item: &SessionStreamItem, ctx: &RouteContext) -> Route {
    let event = &item.event;
    if matches!(event, SessionEvent::Rewound {}) {
        return Route::Reset;
    }
    if item.seq.is_some_and(|seq| seq <= ctx.applied_seq) {
        return Route::Skip;
    }
    if ctx.self_id.is_none() {
        return Route::Apply;
    }
    let author = item.author.as_ref();
    let foreign = is_foreign(author, ctx.self_id);
    if foreign && matches!(event, SessionEvent::PartialText { .. }) {
        return Route::Drop;
    }
    if ctx.held > 0 {
        return if is_own(author, ctx.self_id) {
            Route::Flush
        } else {
            Route::Hold
        };
    }
    if foreign && matches!(event, SessionEvent::UserMessage { .. }) && ctx.own_turn_streaming {
        return Route::Apply;
    }
    if foreign {
        return Route::Hold;
    }
    Route::Apply
}

pub fn turn_author_after(
    current: TurnAuthor,
    item: &SessionStreamItem,
    self_id: Option<&str>,
    was_streaming: bool,
) -> TurnAuthor {
    let author = author_of(item.author.as_ref(), self_id);
    // A user message opens a turn only when none is running; mid-turn it waits for the next one.
    if matches!(item.event, SessionEvent::UserMessage { .. }) {
        return if was_streaming {
            current
        } else {
            author.unwrap_or_default()
        };
    }
    author.unwrap_or(current)
}

fn turn_kind(event: &SessionEvent) -> Option<TurnKind> {
    match event {
        SessionEvent::UserMessage { .. } => Some(TurnKind::User),
        SessionEvent::AssistantText { .. } | SessionEvent::Thinking { .. } => {
            Some(TurnKind::Assistant)
        }
        SessionEvent::ToolUse { .. } | SessionEvent::ToolResult { .. } => Some(TurnKind::Tool),
        _ => None,
    }
}

pub fn is_commit(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::UserMessage { .. }
            | SessionEvent::AssistantText { .. }
            | SessionEvent::ToolResult { .. }
    )
}

fn is_turn_end(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
    )
}

fn is_wait(event: &SessionEvent) -> bool {
    is_turn_end(event)
        || matches!(
            event,
            SessionEvent::PermissionAsk { .. } | SessionEvent::QuestionAsk { .. }
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSummary {
    pub rev: Option<u64>,
    pub turns: Vec<PendingTurn>,
    pub device: Option<String>,
    pub working: bool,
    pub flushable: bool,
}

pub fn held_summary(held: &[Arrival]) -> HeldSummary {
    let mut turns = Vec::new();
    // Thinking and tool-use rows carry the previous rev and ride with the next commit.
    let mut riders: Vec<TurnKind> = Vec::new();
    let mut rev = None;
    let mut device = None;
    for arrival in held {
        let item = &arrival.item;
        if let Some(author) = &item.author {
            device = Some(author.device.clone());
        }
        let Some(kind) = turn_kind(&item.event) else {
            continue;
        };
        if !riders.contains(&kind) {
            riders.push(kind);
        }
        if is_commit(&item.event) {
            turns.push(PendingTurn {
                rev: item.rev,
                kinds: std::mem::take(&mut riders),
            });
            rev = Some(item.rev);
        }
    }
    let last = held.last().map(|a| &a.item.event);
    HeldSummary {
        rev,
        device,
        working: last.is_some_and(|e| !is_turn_end(e)),
        flushable: !turns.is_empty() || last.is_some_and(is_wait),
        turns,
    }
}

/// Who opened the last turn among rows after `after_seq` (`None`: no user message among them),
/// and the last other device among them.
pub struct Openers {
    pub turn_author: Option<TurnAuthor>,
    pub device: Option<String>,
}

pub fn turn_openers(entries: &[SessionLogEntry], after_seq: i64, self_id: Option<&str>) -> Openers {
    let mut openers = Openers {
        turn_author: None,
        device: None,
    };
    for entry in entries.iter().filter(|e| e.seq > after_seq) {
        let SessionEvent::UserMessage { author, .. } = &entry.event else {
            continue;
        };
        openers.turn_author = Some(author_of(author.as_ref(), self_id).unwrap_or_default());
        if let Some(other) = attributed(author.as_ref()).filter(|a| !is_own(Some(a), self_id)) {
            openers.device = Some(other.device.clone());
        }
    }
    openers
}
