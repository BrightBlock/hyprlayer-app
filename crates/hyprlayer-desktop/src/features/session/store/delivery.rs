use std::collections::{HashMap, HashSet};

use hyprlayer_client::session::transcript::{ItemKind, add_user_message};
use hyprlayer_core::slash;
use hyprlayer_core::{Harness, SessionEvent, SessionState};
use hyprlayer_proto::WireError;

use super::super::sync::{SyncInput, SyncState, TurnAuthor, author_of};
use super::controls::{open_failed_start, restart};
use super::restore::resume;
use super::sync::{pull_now, sync_input};
use super::{
    Ctx, Deferred, Effect, Fold, HandBack, Hold, Later, Link, Outgoing, Pull, QueuedMessage,
    Relaunch, SendBase, SendHow, SessionEntry, Timing, Until, is_busy, is_working, stamp,
};

pub fn handed_back_by(event: &SessionEvent) -> Option<HandBack> {
    match event {
        SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            ..
        } if state == "cancelled" => Some(HandBack::Declined(command_uuid.clone())),
        // WHY: the server relaunches a harness in place only once it holds no message, so one
        // sent as it relaunches is the new harness's.
        SessionEvent::Exited { .. } => Some(HandBack::All),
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
    entry
        .queued
        .retain(|m| !(m.cancelling && m.delivered() && which.takes(m)));
    let mut back: Vec<bool> = entry
        .queued
        .iter()
        .map(|m| m.delivered() && which.takes(m) && !defer_hand_back(receipts, m))
        .collect();
    for (m, _) in entry.queued.iter_mut().zip(&back).filter(|(_, b)| **b) {
        m.client_message_id = None;
        m.unconfirmed = false;
    }
    if unechoed {
        let returned = take_unechoed(entry, which);
        back.splice(0..0, std::iter::repeat_n(true, returned.len()));
        entry.queued.splice(0..0, returned);
    }
    let changed = back.contains(&true);
    if changed && entry.view.streaming {
        entry.hold = Hold::HandedBack;
    }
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
    drop_rows(entry, &back);
    back.iter()
        .map(|m| QueuedMessage {
            undelivered: true,
            ..m.unsent()
        })
        .collect()
}

fn drop_rows(entry: &mut SessionEntry, unechoed: &[QueuedMessage]) {
    let ids: HashSet<&str> = unechoed
        .iter()
        .filter_map(|m| m.client_message_id.as_deref())
        .collect();
    entry.view.retain_items(|it| match &it.kind {
        ItemKind::User {
            client_message_id: Some(id),
            ..
        } => it.seq.is_some() || !ids.contains(id.as_str()),
        _ => true,
    });
}

pub(super) fn confirm(entry: &mut SessionEntry, lost: impl Fn(&QueuedMessage) -> bool) {
    let receipts = &mut entry.send_receipts;
    let mut lost = |m: &QueuedMessage| m.delivered() && lost(m) && !defer_hand_back(receipts, m);
    let (asked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.unechoed)
        .into_iter()
        .partition(&mut lost);
    entry.unechoed = kept;
    (entry.queued.iter_mut())
        .filter(|m| lost(m))
        .for_each(|m| m.unconfirmed = true);
    drop_rows(entry, &asked);
    let asked = asked.into_iter().map(|m| QueuedMessage {
        unconfirmed: true,
        ..m
    });
    entry.queued.splice(0..0, asked);
}

pub fn reask(entry: &mut SessionEntry, id: &str, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = if entry.view.taken_back.contains(id) {
        let mut effects = settle_taken_back(entry);
        effects.extend(flush_unless_ended(entry, ctx));
        effects
    } else if !ctx.asks_again || entry.stopped || entry.view.declined.contains(id) {
        let (_, mut effects) = hand_back(entry, &HandBack::Declined(id.to_string()), true);
        effects.extend(flush_unless_ended(entry, ctx));
        effects
    } else {
        confirm(entry, |m| m.is(id));
        match entry.link {
            Link::Attached => settle_unconfirmed(entry, ctx),
            _ => Vec::new(),
        }
    };
    effects.extend(hand_over(entry, ctx));
    effects
}

fn awaits_hand_back(entry: &SessionEntry) -> bool {
    (entry.queued.iter().chain(&entry.unechoed))
        .filter_map(|m| m.client_message_id.as_ref())
        .any(|id| entry.send_receipts.get(id) == Some(&true))
}

pub(super) fn drop_removed<'a>(
    entry: &mut SessionEntry,
    removed: impl IntoIterator<Item = &'a String>,
) {
    let removed: HashSet<&str> = removed.into_iter().map(String::as_str).collect();
    let kept =
        |m: &QueuedMessage| (m.client_message_id.as_deref()).is_none_or(|id| !removed.contains(id));
    entry.queued.retain(kept);
    entry.unechoed.retain(kept);
}

pub(super) fn settle_taken_back(entry: &mut SessionEntry) -> Vec<Effect> {
    let ids = &entry.view.taken_back;
    let receipts = &mut entry.send_receipts;
    let mut mine = |m: &QueuedMessage| {
        (m.client_message_id.as_ref()).is_some_and(|id| ids.contains(id))
            && !defer_hand_back(receipts, m)
    };
    let (unechoed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.unechoed)
        .into_iter()
        .partition(&mut mine);
    entry.unechoed = kept;
    let (queued, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(mine);
    entry.queued = kept;
    drop_rows(entry, &unechoed);
    let back: Vec<QueuedMessage> = (unechoed.iter().chain(&queued))
        .filter(|m| !m.cancelling)
        .map(QueuedMessage::unsent)
        .collect();
    (!back.is_empty())
        .then_some(Effect::Returned(back))
        .into_iter()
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

pub(super) fn settle_unechoed(entry: &mut SessionEntry, echoed: &HashSet<&str>) {
    entry.unechoed.retain(|m| {
        !m.client_message_id
            .as_deref()
            .is_some_and(|id| echoed.contains(id))
    });
}

pub fn settle_folded(entry: &mut SessionEntry, attaching: bool, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = settle_lost_rewind(entry);
    if !entry.queued.iter().any(QueuedMessage::delivered) && entry.unechoed.is_empty() {
        return effects;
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
    drop_removed(entry, &entry.view.removed.clone());
    effects.extend(settle_taken_back(entry));
    // WHY: one sent as its harness was relaunched may be with the new harness, which the server knows.
    if ctx.asks_again && !entry.stopped && (attaching || entry.link == Link::Attached) {
        confirm(entry, |m| m.held_after_seq.is_some_and(|seq| seq < ended));
        ended = -1;
    }
    let which = HandBack::Logged {
        declined: entry.view.declined.clone(),
        ended,
    };
    let (returned, back) = hand_back(entry, &which, true);
    effects.extend(back);
    if returned {
        effects.extend(flush_unless_ended(entry, ctx));
    }
    effects
}

// WHY: a rewind empties this queue into the composer once it is done, and its reply can be lost.
fn settle_lost_rewind(entry: &mut SessionEntry) -> Vec<Effect> {
    let reset_rev = entry.sync.as_ref().map(|s| s.reset_rev);
    if entry
        .rewinding
        .take()
        .is_none_or(|at| reset_rev <= Some(at))
    {
        return Vec::new();
    }
    let (sent, unsent): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(QueuedMessage::delivered);
    entry.queued = sent;
    (!unsent.is_empty())
        .then_some(Effect::Returned(unsent))
        .into_iter()
        .collect()
}

// Another device's turn would refuse it as stale, and a starting session may have no harness yet.
fn steers_into(entry: &SessionEntry) -> bool {
    entry.harness.is_some()
        && entry.view.state != SessionState::Starting
        && entry.turn_author != TurnAuthor::Other
        && !runs_agy_builtin(entry)
}

// WHY: agy's session/cancel kills running commands, so its chat has no send that cuts the turn.
pub fn can_cut_to_send(entry: &SessionEntry) -> bool {
    entry.harness != Some(Harness::Antigravity)
}

// WHY: agy is only known to run a `/` command that opens a turn. Codex declines its own during
// one, while a message sent after it would join that turn.
fn opens_its_own_turn(entry: &SessionEntry, message: &QueuedMessage) -> bool {
    match entry.harness {
        Some(Harness::Antigravity) => message.text.trim_start().starts_with('/'),
        Some(Harness::Codex) => {
            message.prompt_name.is_none()
                && slash::protocol(
                    &hyprlayer_core::agent::support(Harness::Codex).slash,
                    &message.text,
                )
                .is_some()
        }
        _ => false,
    }
}

// WHY: a harness can decline a message after the turn it missed, so later ones wait for its answer.
// Only a server with `send_repeats` can be asked again for one that never came.
fn awaits_answer(entry: &SessionEntry, ctx: &Ctx) -> bool {
    awaits_hand_back(entry) || ctx.asks_again && entry.queued.iter().any(QueuedMessage::delivered)
}

fn runs_agy_builtin(entry: &SessionEntry) -> bool {
    entry.harness == Some(Harness::Antigravity)
        && entry
            .view
            .items
            .iter()
            .rev()
            .find_map(|it| match &it.kind {
                ItemKind::User { text, .. } => Some(slash::invocation(text)),
                _ => None,
            })
            .flatten()
            .is_some_and(|(name, _)| {
                slash::find(
                    &hyprlayer_core::agent::support(Harness::Antigravity).slash,
                    name,
                )
                .is_some()
            })
}

pub fn send_message(entry: &mut SessionEntry, message: QueuedMessage, ctx: &Ctx) -> Vec<Effect> {
    entry.stopped = false;
    entry.typed += 1;
    let message = QueuedMessage {
        typed: entry.typed,
        ..message
    };
    // WHY: once the server stops relaunching a failing harness, only a restart retries it.
    if !entry.live && entry.link == Link::Detached && open_failed_start(&entry.view).is_some() {
        return restart(entry, Relaunch::default(), Some(message));
    }
    if entry.link == Link::Attached
        && entry.live
        && (is_busy(&entry.view) || awaits_answer(entry, ctx))
    {
        entry.queued.push(message);
        return deliver_waiting(entry, ctx);
    }
    // Senders that skip the composer's guard pull first.
    if entry.sync.as_ref().is_some_and(|s| !s.can_send()) {
        return defer_pulled(entry, message, Later::Deliver { queued: false }, ctx);
    }
    deliver_message(entry, message, false, ctx)
}

pub fn deliver_message(
    entry: &mut SessionEntry,
    message: QueuedMessage,
    queued: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    // Resume before adding the optimistic item: a session another device drove meanwhile replays
    // those turns first, so they land above this prompt.
    if (entry.link != Link::Attached || !entry.live) && !entry.handed_over {
        let mut effects = Vec::new();
        if entry.link == Link::Attached {
            entry.link = Link::Detached;
            effects.push(Effect::Detach);
        }
        entry.deferred.push(Deferred {
            message,
            how: Later::Deliver { queued },
            until: Until::Resumed,
        });
        effects.extend(resume(entry, Fold::CatchUp));
        return effects;
    }
    // The resume attached mid-turn, or a pull showed one running: it would land inside that turn.
    // Working, not busy: a resumed log can re-show a dead process's ask, which must not block.
    if is_working(&entry.view) || awaits_answer(entry, ctx) {
        if queued {
            entry.flushing = false;
        }
        put_back(entry, message);
        return deliver_waiting(entry, ctx);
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
    entry.hold = Hold::None;
    entry.stop_unsettled = None;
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

fn put_back(entry: &mut SessionEntry, message: QueuedMessage) -> usize {
    let at = (entry.queued.iter())
        .position(|m| m.typed > message.typed)
        .unwrap_or(entry.queued.len());
    entry.queued.insert(at, message);
    at
}

fn waits_before(entry: &SessionEntry, typed: u64) -> bool {
    (entry.queued.iter().filter(|m| !m.delivered()))
        .chain(entry.deferred.iter().map(|d| &d.message))
        .any(|m| m.typed < typed)
}

fn first_waiting(entry: &SessionEntry) -> Option<usize> {
    entry.queued.iter().position(|m| !m.delivered())
}

fn next_into_turn(entry: &SessionEntry) -> Option<&QueuedMessage> {
    first_waiting(entry)
        .map(|at| &entry.queued[at])
        .filter(|m| !opens_its_own_turn(entry, m))
}

fn hand_over_first(entry: &mut SessionEntry, now: bool, ctx: &Ctx) -> Vec<Effect> {
    first_waiting(entry)
        .map(|at| hand_over_at(entry, at, now, ctx))
        .unwrap_or_default()
}

fn hand_over_at(entry: &mut SessionEntry, at: usize, now: bool, ctx: &Ctx) -> Vec<Effect> {
    if entry.sync.as_ref().is_some_and(|s| !s.can_send()) {
        let message = entry.queued.remove(at);
        return defer_pulled(entry, message, Later::HandOver { now }, ctx);
    }
    let typed = entry.queued[at].typed;
    let older_parked = |d: &Deferred| d.until == Until::Pulled && d.message.typed < typed;
    if entry.deferred.iter().any(older_parked) {
        let message = entry.queued.remove(at);
        entry.deferred.push(Deferred {
            message,
            how: Later::HandOver { now },
            until: Until::Pulled,
        });
        return Vec::new();
    }
    send_into_turn(entry, at, now, ctx)
}

fn send_into_turn(entry: &mut SessionEntry, at: usize, now: bool, ctx: &Ctx) -> Vec<Effect> {
    let id = (ctx.mint)();
    let chip = &mut entry.queued[at];
    let message = chip.clone();
    chip.client_message_id = Some(id.clone());
    chip.held_after_seq = Some(entry.applied_seq);
    vec![Effect::Send(Outgoing {
        client_message_id: id,
        message,
        base_rev: entry.sync.as_ref().map(|s| s.local_rev),
        how: SendHow::HandOver { now },
    })]
}

pub fn hand_over(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    let takes = entry.link == Link::Attached
        && entry.hold == Hold::None
        && !awaits_hand_back(entry)
        && is_working(&entry.view)
        && steers_into(entry);
    let due =
        |entry: &SessionEntry| next_into_turn(entry).is_some_and(|m| m.timing != Timing::TurnEnd);
    let mut effects = Vec::new();
    while takes && due(entry) {
        let now = ctx.send_now && next_into_turn(entry).is_some_and(|m| m.timing == Timing::Now);
        effects.extend(hand_over_first(entry, now, ctx));
    }
    effects
}

fn deliver_waiting(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    let now = |m: &QueuedMessage| !m.delivered() && m.timing == Timing::Now;
    if entry.queued.iter().any(now) {
        send_waiting_now(entry, ctx)
    } else {
        hand_over(entry, ctx)
    }
}

pub fn send_waiting_now(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !is_busy(&entry.view) {
        return flush_queued_message(entry, ctx);
    }
    if !steers_into(entry) {
        return Vec::new();
    }
    if first_waiting(entry).is_none() {
        let waits = ctx.send_now && !entry.queued.is_empty();
        return waits
            .then_some(Effect::SendWaitingNow)
            .into_iter()
            .collect();
    }
    if awaits_hand_back(entry) {
        return Vec::new();
    }
    if next_into_turn(entry).is_none() {
        return match ctx.send_now && can_cut_to_send(entry) {
            true => hand_over_first(entry, true, ctx),
            false => Vec::new(),
        };
    }
    let mut effects = Vec::new();
    let mut now = ctx.send_now;
    while next_into_turn(entry).is_some() {
        effects.extend(hand_over_first(entry, now, ctx));
        now = false;
    }
    effects
}

fn direct_send_failure(message: QueuedMessage, stale: bool, error: WireError) -> Vec<Effect> {
    std::iter::once(Effect::Returned(vec![message]))
        .chain((!stale).then_some(Effect::Failed(error)))
        .collect()
}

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
    let dropped = error.code == WireError::disconnected().code;
    let mut effects = Vec::new();
    match send.how {
        SendHow::Direct { base, .. } if dropped && ctx.asks_again && !entry.stopped => {
            confirm(entry, |m| m.is(&id));
            unsent_turn(entry, base, ctx.self_id);
            stamp(entry, ctx.now);
        }
        SendHow::Direct {
            item_id,
            base,
            queued,
        } => {
            if not_found {
                let back = take_unechoed(entry, &mine);
                unsent_turn(entry, base, ctx.self_id);
                stamp(entry, ctx.now);
                if entry.stopped {
                    return (!back.is_empty())
                        .then_some(Effect::Returned(back))
                        .into_iter()
                        .collect();
                }
                if !queued && entry.link == Link::Attached {
                    entry.link = Link::Detached;
                    entry.live = false;
                    let mut effects = vec![Effect::Detach];
                    for message in back {
                        entry.deferred.push(Deferred {
                            message,
                            how: Later::Deliver { queued: false },
                            until: Until::Resumed,
                        });
                    }
                    effects.extend(resume(entry, Fold::CatchUp));
                    return effects;
                }
                entry.queued.splice(0..0, back);
                // The watch's reply that finds the session flushes it; asked now, not after its backoff.
                return vec![Effect::Watch];
            }
            entry.view.retain_items(|it| it.id != item_id);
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
            effects.extend(direct_send_failure(send.message, stale.is_some(), error));
        }
        SendHow::HandOver { now } => {
            let at = entry.queued.iter().position(|m| m.is(&id));
            if let (Some(at), true, false) = (at, dropped, entry.stopped) {
                entry.queued[at].unconfirmed = true;
                return effects;
            }
            let returned = stale.is_none() && !not_found;
            if returned || entry.stopped {
                entry.queued.retain(|m| !m.is(&id));
                effects.push(Effect::Returned(vec![send.message]));
                if returned {
                    effects.push(Effect::Failed(error));
                }
                return effects;
            }
            // WHY: kept for the turn's end, whose flush pulls first and resumes a harness not yet live.
            if let Some(at) = at {
                entry.queued[at].client_message_id = None;
            }
            if entry.view.streaming {
                entry.hold = Hold::HandedBack;
            }
            let Some(s) = stale else {
                if !is_busy(&entry.view) {
                    effects.push(Effect::Watch);
                }
                return effects;
            };
            let missed = entry
                .sync
                .as_ref()
                .is_some_and(|sync| s.committed_rev > sync.local_rev);
            let again = at.filter(|_| now && missed && entry.view.streaming);
            let again = again.map(|at| entry.queued.remove(at));
            effects.extend(sync_input(
                entry,
                SyncInput::Stale {
                    rev: s.rev,
                    committed_rev: s.committed_rev,
                },
                ctx,
            ));
            match again {
                Some(message) => {
                    effects.extend(defer_pulled(entry, message, Later::HandOver { now }, ctx));
                }
                None if !is_busy(&entry.view) => effects.extend(requeued(entry, ctx)),
                None => {}
            }
        }
    }
    effects
}

// WHY: the link dropped before the server's reply, so it may or may not have the message. It
// ignores one it already took in; a server without `send_now` would run it twice.
pub(super) fn settle_unconfirmed(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if !ctx.send_now {
        let (back, kept) = std::mem::take(&mut entry.queued)
            .into_iter()
            .partition::<Vec<_>, _>(|m| m.unconfirmed);
        entry.queued = kept;
        return (!back.is_empty())
            .then(|| Effect::Returned(back.iter().map(QueuedMessage::unsent).collect()))
            .into_iter()
            .collect();
    }
    let base_rev = entry.sync.as_ref().map(|s| s.local_rev);
    if !ctx.asks_again {
        return repeat_into_turn(entry, base_rev);
    }
    // WHY: one the user took back is never sent again; if it was read after all, the log shows it.
    let (taken_back, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(|m| m.unconfirmed && m.cancelling);
    entry.queued = kept;
    let mut effects: Vec<Effect> = (taken_back.into_iter())
        .filter_map(|m| m.client_message_id)
        .map(|client_message_id| Effect::Cancel { client_message_id })
        .collect();
    for at in 0..entry
        .queued
        .iter()
        .rposition(|m| m.unconfirmed)
        .map_or(0, |last| last + 1)
    {
        let refused_ahead =
            !entry.queued[at].delivered() && !opens_its_own_turn(entry, &entry.queued[at]);
        if refused_ahead {
            effects.extend(send_into_turn(entry, at, false, ctx));
            continue;
        }
        let m = &mut entry.queued[at];
        if let (true, Some(id)) = (std::mem::take(&mut m.unconfirmed), &m.client_message_id) {
            effects.push(Effect::Send(Outgoing {
                client_message_id: id.clone(),
                how: SendHow::HandOver {
                    now: m.timing == Timing::Now,
                },
                message: QueuedMessage {
                    client_message_id: None,
                    ..m.clone()
                },
                base_rev,
            }));
        }
    }
    effects
}

fn repeat_into_turn(entry: &mut SessionEntry, base_rev: Option<u64>) -> Vec<Effect> {
    let busy = is_busy(&entry.view);
    (entry.queued.iter_mut())
        .filter(|m| m.unconfirmed)
        .filter_map(|m| {
            m.unconfirmed = false;
            let id = m.client_message_id.take()?;
            let message = m.clone();
            m.client_message_id = busy.then(|| id.clone());
            busy.then_some(Effect::Send(Outgoing {
                client_message_id: id,
                how: SendHow::HandOver {
                    now: message.timing == Timing::Now,
                },
                message,
                base_rev,
            }))
        })
        .collect()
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

// WHY: the relaunch would send it as the first message, which a harness that dies again loses, and
// would start a chat again that someone ended.
pub(super) fn flush_unless_ended(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    match entry.view.state {
        SessionState::Crashed => Vec::new(),
        SessionState::Killed if !entry.handed_over => Vec::new(),
        _ => flush_queued_message(entry, ctx),
    }
}

pub fn flush_queued_message(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    // One flush per session: a pull's own trailing flush must not overtake the one waiting on it.
    if is_busy(&entry.view) || entry.flushing {
        return Vec::new();
    }
    let Some(at) = first_waiting(entry) else {
        return Vec::new();
    };
    if awaits_answer(entry, ctx) {
        return match entry.link == Link::Detached && !entry.handed_over {
            true => resume(entry, Fold::CatchUp),
            false => Vec::new(),
        };
    }
    if waits_before(entry, entry.queued[at].typed) {
        return Vec::new();
    }
    let next = entry.queued.remove(at);
    entry.flushing = true;
    // Another client's send is still in flight: sending now would only 409.
    if behind(entry) {
        return defer_pulled(entry, next, Later::Deliver { queued: true }, ctx);
    }
    deliver_message(entry, next, true, ctx)
}

pub(super) fn behind(entry: &SessionEntry) -> bool {
    entry.sync.as_ref().is_some_and(SyncState::behind)
}

// A flush gave its message back: a pull that closed the gap meanwhile found nothing to send.
pub(super) fn requeued(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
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

pub(super) fn defer_pulled(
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
pub(super) fn resolve(entry: &mut SessionEntry, until: Until, ctx: &Ctx) -> Vec<Effect> {
    let mut effects = Vec::new();
    while let Some(d) = take_first_due(entry, until) {
        let still_behind = until == Until::Pulled && behind(entry);
        let waits_ahead = waits_before(entry, d.message.typed);
        effects.extend(match d.how {
            Later::Deliver { queued: true } if still_behind => {
                put_back(entry, d.message);
                requeued(entry, ctx)
            }
            Later::Deliver { queued: false } if still_behind && waits_ahead => {
                put_back(entry, d.message);
                Vec::new()
            }
            Later::Deliver { queued } => deliver_message(entry, d.message, queued, ctx),
            Later::HandOver { now } if waits_ahead || awaits_hand_back(entry) => {
                let timing = match (now, d.message.timing) {
                    (true, _) => Timing::Now,
                    (false, Timing::TurnEnd) => Timing::NextStep,
                    (false, timing) => timing,
                };
                let message = d.message;
                put_back(entry, QueuedMessage { timing, ..message });
                Vec::new()
            }
            Later::HandOver { now } => {
                let at = put_back(entry, d.message);
                send_into_turn(entry, at, now, ctx)
            }
        });
    }
    effects
}

fn take_first_due(entry: &mut SessionEntry, until: Until) -> Option<Deferred> {
    let (at, _) = (entry.deferred.iter().enumerate())
        .filter(|(_, d)| d.until == until)
        .min_by_key(|(_, d)| d.message.typed)?;
    Some(entry.deferred.remove(at))
}

pub(super) fn abandon_resumed(entry: &mut SessionEntry, keep: bool) -> Vec<Effect> {
    let (due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.deferred)
        .into_iter()
        .partition(|d| d.until == Until::Resumed);
    entry.deferred = kept;
    let mut returned = Vec::new();
    for d in due {
        match d.how {
            Later::Deliver { queued: true, .. } => {
                entry.flushing = false;
                put_back(entry, d.message);
            }
            _ if keep => {
                put_back(
                    entry,
                    QueuedMessage {
                        undelivered: true,
                        ..d.message
                    },
                );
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

pub fn cancel_queued_message(entry: &mut SessionEntry, index: usize) -> Vec<Effect> {
    let Some(chip) = entry.queued.get_mut(index) else {
        return Vec::new();
    };
    match &chip.client_message_id {
        // Taken in already, or a server that predates withdrawing: its echo clears the chip.
        Some(id) => {
            chip.cancelling = true;
            vec![Effect::Cancel {
                client_message_id: id.clone(),
            }]
        }
        None => {
            entry.queued.remove(index);
            Vec::new()
        }
    }
}

pub fn cancelled(entry: &mut SessionEntry, id: &str, withdrawn: bool, ctx: &Ctx) -> Vec<Effect> {
    if !withdrawn {
        (entry.queued.iter_mut())
            .filter(|m| m.is(id))
            .for_each(|m| m.cancelling = false);
        return Vec::new();
    }
    entry.queued.retain(|m| !m.is(id));
    flush_queued_message(entry, ctx)
}
