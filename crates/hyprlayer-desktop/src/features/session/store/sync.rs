use hyprlayer_client::session::sync::merge_entries;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::models::{ClientRef, RevisedTurn, SessionRev, SessionTurns};
use hyprlayer_core::SessionState;
use hyprlayer_proto::WireError;

use super::super::sync::{
    attributed, held_summary, transition, turn_openers, PendingTurn, SyncEffect, SyncInput,
    SyncState,
};
use super::delivery::{flush_queued_message, resolve, settle_folded};
use super::dispatch::{apply_held, end_stream, report_held, trim_held};
use super::restore::{idle_view, resync};
use super::{epoch_advanced, stamp, Ctx, Divider, Effect, Link, Pull, Revs, SessionEntry, Until};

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
            attributed(a.item.author.as_ref())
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
pub(super) fn start_reload(entry: &mut SessionEntry) -> Vec<Effect> {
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
pub(super) fn finish_reload(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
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

/// `onRevised`: another client's turn moved the session's rev.
pub fn revised(
    entry: &mut SessionEntry,
    rev: u64,
    turns: &[RevisedTurn],
    author: Option<&ClientRef>,
    working: bool,
    ctx: &Ctx,
) -> Vec<Effect> {
    let kinds = turns.iter().fold(Vec::new(), |mut acc, turn| {
        if !acc.contains(&turn.kind) {
            acc.push(turn.kind);
        }
        acc
    });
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

#[cfg(test)]
mod tests {
    use hyprlayer_core::SessionEvent;

    use super::super::tests::restored;
    use super::*;
    use crate::features::session::sync::{Arrival, SyncPhase};
    use hyprlayer_core::models::SessionStreamItem;

    fn agent() -> ClientRef {
        ClientRef {
            client_id: "agent:child-1".into(),
            device: "hyprlayer".into(),
        }
    }

    fn held_agent_turn(rev: u64) -> Arrival {
        Arrival {
            item: SessionStreamItem {
                seq: Some(rev as i64),
                created_at: None,
                rev,
                author: Some(agent()),
                event: SessionEvent::UserMessage {
                    text: "[from agent child] done".into(),
                    stage: None,
                    prompt_name: None,
                    client_message_id: None,
                    author: Some(agent()),
                },
            },
            received_at: 0.0,
        }
    }

    fn compacting_session() -> SessionEntry {
        let mut entry = restored(Vec::new(), true);
        entry.link = Link::Attached;
        entry
    }

    #[test]
    fn an_agents_revision_mid_compaction_is_never_a_load_strip() {
        let mint = || "send".to_string();
        let ctx = Ctx {
            now: 0.0,
            self_id: Some("desk"),
            mint: &mint,
        };
        let mut entry = compacting_session();
        let turns = [RevisedTurn {
            seq: 5,
            kind: hyprlayer_core::models::TurnKind::User,
        }];
        revised(&mut entry, 5, &turns, Some(&agent()), true, &ctx);

        let sync = entry.sync.as_ref().expect("sync state");
        assert!(!sync.behind());
        assert_eq!(sync.phase, SyncPhase::InSync);
        assert_eq!(sync.author_device, None);
        assert_eq!(sync.working_device, None);
    }

    #[test]
    fn a_held_agent_turn_names_no_device() {
        let summary = held_summary(&[held_agent_turn(5)]);
        assert_eq!(summary.device, None);
    }
}
