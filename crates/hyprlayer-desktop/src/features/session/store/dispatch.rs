use std::collections::HashSet;

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem, reduce_event};
use hyprlayer_core::SessionEvent;
use hyprlayer_core::models::{LogCursor, SessionStreamItem};
use hyprlayer_server::streams::SessionFrame;

use super::super::sync::{
    Arrival, Route, RouteContext, SyncInput, TurnAuthor, held_summary, route, turn_author_after,
};
use super::controls::respond_permission;
use super::delivery::{
    drop_removed, flush_queued_message, hand_back, hand_over, handed_back_by, settle_delivered,
    settle_taken_back, settle_unechoed,
};
use super::sync::{pull_now, sync_input};
use super::{Ctx, Effect, Hold, Link, Pull, SessionEntry, is_awaiting, stamp};

pub fn dispatch(entry: &mut SessionEntry, frame: SessionFrame, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = receive(entry, frame, ctx);
    effects.extend(hand_over(entry, ctx));
    effects
}

pub(super) fn receive(entry: &mut SessionEntry, frame: SessionFrame, ctx: &Ctx) -> Vec<Effect> {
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
            let mut effects = Vec::new();
            if let SessionEvent::Rewound {
                removed,
                taken_back,
                ..
            } = &item.event
            {
                drop_removed(entry, removed);
                entry.view.taken_back.extend(taken_back.iter().cloned());
                effects.extend(settle_taken_back(entry));
            }
            let reset_rev = entry.sync.as_ref().map_or(0, |s| s.reset_rev);
            if item.rev > reset_rev {
                effects.extend(sync_input(entry, SyncInput::Reset, ctx));
            }
            effects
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

pub(super) fn apply_synced(
    entry: &mut SessionEntry,
    item: &SessionStreamItem,
    ctx: &Ctx,
) -> Vec<Effect> {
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

pub(super) fn report_held(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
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
            && *seq == arrival.item.seq
        {
            *at = Some(arrival.received_at);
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
    let stopping = entry.link == Link::Attached && !entry.live;
    let seq = synced.and_then(|item| item.seq);
    reduce_event(&mut entry.view, event, seq);
    if stopping && !matches!(event, SessionEvent::Exited { .. }) {
        entry.view.streaming = false;
        entry.view.state = hyprlayer_core::SessionState::Killed;
    }
    entry
        .view
        .note_time(event, synced.and_then(|i| i.created_at).unwrap_or(ctx.now));
    mode_fields(entry, event);
    entry.hold = hold_after(entry.hold, event);
    if matches!(
        event,
        SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
    ) {
        entry.stop_unsettled = None;
    }
    if let SessionEvent::UserMessage {
        client_message_id: Some(id),
        ..
    } = event
        && !id.is_empty()
    {
        settle_delivered(entry, id, ctx.now);
        settle_unechoed(entry, &HashSet::from([id.as_str()]));
    }
    let mut effects = settle_taken_back(entry);
    let handed = handed_back_by(event);
    if let Some(which) = &handed {
        effects.extend(hand_back(entry, which, true).1);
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

    let auto_allowed = !stopping
        && match event {
            SessionEvent::PermissionAsk {
                tool_name,
                always_ask,
                ..
            } => !always_ask && entry.auto_allow.contains(tool_name),
            _ => false,
        };
    if !stopping && !was_needs_you && is_awaiting(&entry.view) && !auto_allowed {
        effects.push(Effect::NeedsYou);
    }
    if let (true, SessionEvent::PermissionAsk { request_id, .. }) = (auto_allowed, event) {
        effects.extend(respond_permission(entry, request_id, true, None, ctx));
    }
    let declined = matches!(event, SessionEvent::CommandLifecycle { .. }) && handed.is_some();
    // A decline can land after the turn it missed has ended.
    if !stopping && (matches!(event, SessionEvent::TurnDone { .. }) || declined) {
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

fn hold_after(hold: Hold, event: &SessionEvent) -> Hold {
    match event {
        SessionEvent::TurnDone { .. }
        | SessionEvent::Exited { .. }
        | SessionEvent::Relaunched { .. } => Hold::None,
        _ if hold == Hold::HandedBack => Hold::HandedBack,
        SessionEvent::PermissionResolved { allow: false, .. }
        | SessionEvent::QuestionAnswered { .. } => Hold::AskSettled,
        SessionEvent::PermissionResolved { .. } => Hold::None,
        _ if hold == Hold::AskSettled => Hold::None,
        _ => hold,
    }
}

// Live-only: the server never persists mode events, so a replayed log has none.
fn mode_fields(entry: &mut SessionEntry, event: &SessionEvent) {
    match event {
        SessionEvent::PermissionModeChanged { mode } => {
            entry.permission_mode = Some(*mode);
            entry.confirmed_permission_mode = Some(*mode);
        }
        SessionEvent::PlanModeChanged { active } => entry.planning = *active,
        SessionEvent::Relaunched { .. } | SessionEvent::Exited { .. } => entry.planning = false,
        _ => {}
    }
}

/// The session exited: its stream is dead, whether the exit came on it or in a pulled page.
pub(super) fn end_stream(entry: &mut SessionEntry) -> Vec<Effect> {
    entry.live = false;
    if entry.link == Link::Detached {
        return Vec::new();
    }
    entry.link = Link::Detached;
    vec![Effect::Detach]
}
