use std::collections::HashMap;

use hyprlayer_client::session::sync::merge_entries;
use hyprlayer_client::session::transcript::{
    Attachment, ItemKind, SessionView, TranscriptItem, close_open_assistant,
    has_pending_permission, is_terminal, parked_state, reduce_event, restored_view,
    settle_unwaited_asks,
};
use hyprlayer_core::models::LogCursor;
use hyprlayer_core::models::session::ExitOutcome;
use hyprlayer_core::{Harness, PermissionMode, SessionEvent, SessionState};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::SessionFrame;

use super::super::sync::{SyncInput, TurnAuthor, turn_openers};
use super::controls::{open_auth_prompt, open_failed_start, settle_owed};
use super::delivery::{
    abandon_resumed, confirm, flush_queued_message, hand_over, resolve, settle_folded,
    settle_unconfirmed,
};
use super::dispatch::receive;
use super::sync::{finish_reload, sync_input};
use super::{
    Ctx, Effect, Fetched, Fold, Hold, Link, Meta, Pull, Read, ReadFor, Revs, SessionEntry, Until,
    epoch_advanced, stamp, truthy,
};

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
                .filter(|kept| !kept.is_empty())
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
    // WHY: an attach seeds a live turn's text again, and the log holds a dead turn's as far as it was saved.
    view.retain_items(|it| {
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

pub(super) fn apply_fold(entry: &mut SessionEntry, folded: Folded) {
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
    let mut unsent = meta.unsent;
    let typed = (unsent.unechoed.iter_mut().chain(&mut unsent.queued))
        .zip(1..)
        .fold(0, |_, (message, typed)| {
            message.typed = typed;
            typed
        });
    let mut entry = SessionEntry {
        id: meta.id,
        view: restored_view(view, live),
        workstream_id: meta.workstream_id,
        stage: meta.stage,
        harness: None,
        opened_as: meta.harness,
        measured: None,
        auto_allow: Vec::new(),
        live: false,
        link: Link::Detached,
        owed: None,
        permission_mode: meta.permission_mode,
        confirmed_permission_mode: meta.permission_mode,
        planning: false,
        hold: Hold::None,
        typed,
        queued: unsent.queued,
        unechoed: unsent.unechoed,
        send_receipts: HashMap::new(),
        rewinding: None,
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
        stop_unsettled: None,
        pull: Pull::Idle,
        reloading: false,
        flushing: false,
        deferred: Vec::new(),
        divider: None,
        pending_card_error: None,
    };
    stamp(&mut entry, ctx.now);
    let mut effects = fold_loaded(&mut entry, read, ctx);
    effects.extend(settle_folded(&mut entry, live, ctx));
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
        entry.pending_card_error = None;
        return finish_reload(entry, ctx);
    }
    let (folded, read) = match fetched {
        Fetched::Onto(read) => match fold_onto(entry, &read, ctx.self_id) {
            Some(folded) => (folded, read),
            None => {
                return vec![Effect::ReadLog {
                    fold: Fold::Whole,
                    purpose,
                }];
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
            effects.extend(settle_folded(entry, false, ctx));
            if let Some((before_id, error)) = entry.pending_card_error.take() {
                let after_id =
                    open_failed_start(&entry.view).or_else(|| open_auth_prompt(&entry.view));
                if after_id.is_none_or(|id| id == before_id) {
                    effects.push(Effect::Failed(error));
                }
            }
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
    let shown = match purpose {
        ReadFor::Resume { .. } => {
            entry.link = Link::Detached;
            entry.pending_card_error = None;
            effects.extend(abandon_resumed(entry, false));
            effects.extend(settle_owed(entry));
            error
        }
        ReadFor::Refresh => entry
            .pending_card_error
            .take()
            .map_or(error, |(_, original)| original),
    };
    effects.push(Effect::Failed(shown));
    effects.extend(finish_reload(entry, ctx));
    effects
}

pub(super) fn idle_view() -> SessionView {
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
    entry.live = true;
    entry.hold = Hold::None;
    entry.pending_card_error = None;
    show_open_turn(entry, attach.turn_started_at);
    let mut effects: Vec<Effect> = replayed
        .into_iter()
        .flat_map(|frame| receive(entry, frame, ctx))
        .collect();
    // A mode picked while it came up is the one to keep.
    if entry.owed.is_none() {
        adopt_running_mode(entry, attach.permission_mode);
    }
    entry.harness = Some(attach.harness);
    effects.extend(settle_folded(entry, true, ctx));
    if ctx.asks_again && !entry.stopped {
        confirm(entry, |_| true);
    }
    effects.extend(settle_owed(entry));
    // Relaunching for that pick: the sends wait for the harness that replaces this one.
    if entry.link == Link::Resuming {
        stamp(entry, ctx.now);
        return effects;
    }
    effects.extend(settle_unconfirmed(entry, ctx));
    let delivering = entry.deferred.iter().any(|d| d.until == Until::Resumed);
    // A quiet claude resume emits no init event.
    if !is_terminal(entry.view.state) && !entry.view.streaming {
        close_open_assistant(&mut entry.view);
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
    effects.extend(hand_over(entry, ctx));
    effects
}

pub(super) fn failed_state(view: &SessionView) -> SessionState {
    match view.items.last().map(|it| &it.kind) {
        Some(ItemKind::Exit {
            outcome: ExitOutcome::SpawnFailed,
            ..
        }) => SessionState::SpawnFailed,
        Some(ItemKind::Exit {
            outcome: ExitOutcome::Crashed,
            ..
        }) => SessionState::Crashed,
        _ => SessionState::Idle,
    }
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
    entry.view.state = failed_state(&entry.view);
    stamp(entry, ctx.now);
    let keep = error.code == "harness_crashed_at_start";
    let mut effects = abandon_resumed(entry, keep);
    effects.extend(settle_owed(entry));
    if error.code == "session_stopped" {
        entry.pending_card_error = None;
        effects.extend(finish_reload(entry, ctx));
        return effects;
    }
    let immediate = matches!(
        error.code.as_str(),
        "disconnected"
            | "server_unavailable"
            | "timeout"
            | "protocol"
            | "rewind_refused"
            | "lead_codex_signed_out"
    );
    let card_id = open_failed_start(&entry.view)
        .or_else(|| open_auth_prompt(&entry.view))
        .map(str::to_string);
    if let Some(card_id) = card_id.filter(|_| !immediate && !entry.reloading) {
        entry.pending_card_error = Some((card_id, error));
        effects.push(Effect::ReadLog {
            fold: Fold::CatchUp,
            purpose: ReadFor::Refresh,
        });
    } else {
        entry.pending_card_error = None;
        effects.push(Effect::Failed(error));
    }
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
pub(super) fn adopt_running_mode(entry: &mut SessionEntry, running: Option<PermissionMode>) {
    if let (Some(running), Some(_)) = (running, entry.permission_mode) {
        entry.permission_mode = Some(running);
    }
    entry.confirmed_permission_mode = entry.permission_mode;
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
