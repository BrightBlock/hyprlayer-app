use std::collections::HashSet;

use hyprlayer_client::session::transcript::{
    ItemKind, PermissionDecision, SessionView, TranscriptItem, cancel_pending_prompts, is_terminal,
    parked_state, reduce_event, resolve_permission, resolve_question,
};
use hyprlayer_core::models::{ExitOutcome, QuestionAnswers, RewindReach, SessionStreamItem};
use hyprlayer_core::{Harness, PermissionMode, SessionEvent, SessionState};
use hyprlayer_server::streams::SessionFrame;

use super::super::rows::{GOAL_PROMPT, is_auth_exit};
use super::delivery::{abandon_resumed, drop_removed, hand_back, resolve, settle_taken_back};
use super::dispatch::dispatch;
use super::restore::{Attached, attached, failed_state, resume};
use super::{
    Ctx, Decline, Effect, Fold, HandBack, Hold, Link, Owed, QueuedMessage, Relaunch, SessionEntry,
    Undo, Until, is_busy, is_working, stamp,
};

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
    entry.hold = Hold::AnsweredHere;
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
    entry.hold = Hold::AnsweredHere;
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
        entry.hold = Hold::None;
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
    if is_always_ask(entry, request_id) {
        return respond_permission(entry, request_id, true, None, ctx);
    }
    if !entry.auto_allow.iter().any(|t| t == tool_name) {
        entry.auto_allow.push(tool_name.to_string());
    }
    let siblings: Vec<String> = open_permission_request_ids(entry, Some(tool_name), true)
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

fn is_always_ask(entry: &SessionEntry, request_id: &str) -> bool {
    entry.view.items.iter().any(|it| {
        matches!(
            &it.kind,
            ItemKind::Permission {
                request_id: id,
                always_ask: true,
                ..
            } if id == request_id
        )
    }) || entry
        .view
        .pending_permission
        .as_ref()
        .is_some_and(|p| p.request_id == request_id && p.always_ask)
}

pub fn is_auto_allowed(entry: &SessionEntry, tool_name: &str) -> bool {
    entry.auto_allow.iter().any(|t| t == tool_name)
}

fn open_permission_request_ids(
    entry: &SessionEntry,
    tool: Option<&str>,
    skip_always_ask: bool,
) -> Vec<String> {
    let ids: Vec<String> = entry
        .view
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Permission {
                request_id,
                tool_name,
                decision: None,
                always_ask,
                ..
            } if (!skip_always_ask || !*always_ask) && tool.is_none_or(|t| t == tool_name) => {
                Some(request_id.clone())
            }
            _ => None,
        })
        .collect();
    let pending = entry
        .view
        .pending_permission
        .as_ref()
        .filter(|p| {
            (!skip_always_ask || !p.always_ask)
                && !ids.contains(&p.request_id)
                && tool.is_none_or(|t| t == p.tool_name)
        })
        .map(|p| p.request_id.clone());
    ids.into_iter().chain(pending).collect()
}

pub fn interrupt_session(_entry: &mut SessionEntry) -> Vec<Effect> {
    vec![Effect::Interrupt {
        declines: Vec::new(),
        check: None,
    }]
}

/// Stop: queued messages go back to the composer, withdrawn first, or claude starts them as the
/// interrupt lands; a turn still working after `STOP_ESCALATION` is killed.
pub fn stop_session(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    if entry.link == Link::Resuming {
        entry.stopped = true;
        return cancel_resuming(entry, ctx);
    }
    if entry.link != Link::Attached || !entry.live {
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
    let stop = *entry.stop_unsettled.get_or_insert(ctx.now);
    let mut declines = Vec::new();
    if is_busy(&entry.view) && !is_working(&entry.view) {
        let question = entry
            .view
            .pending_question
            .as_ref()
            .map(|q| q.request_id.clone());
        let permissions = open_permission_request_ids(entry, None, false);
        cancel_pending_prompts(&mut entry.view);
        entry.view.streaming = false;
        entry.view.state = parked_state(&entry.view);
        stamp(entry, ctx.now);
        // WHY: OpenCode's abort and Antigravity's session/cancel cancel their asks themselves; declining first would end the turn or release queued prompts.
        if !matches!(
            entry.harness,
            Some(Harness::Opencode | Harness::Antigravity)
        ) {
            declines = match question {
                Some(id) => vec![Decline::Question(id)],
                None => permissions.into_iter().map(Decline::Permission).collect(),
            };
        }
    }
    vec![Effect::Interrupt {
        declines,
        check: Some(stop),
    }]
}

// WHY: the stopped turn can end behind another device's send, whose items wait for a pull.
fn holds_turn_end(entry: &SessionEntry) -> bool {
    entry
        .held
        .iter()
        .any(|arrival| matches!(arrival.item.event, SessionEvent::TurnDone { .. }))
}

/// `STOP_ESCALATION` after Stop's interrupt.
pub fn stop_check(entry: &mut SessionEntry, stop: f64, ctx: &Ctx) -> Vec<Effect> {
    if entry.stop_unsettled != Some(stop) || !is_working(&entry.view) || holds_turn_end(entry) {
        return Vec::new();
    }
    log::info!("{} did not stop after an interrupt; killing it", entry.id);
    end(entry, ctx, true)
}

pub fn kill_session(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    end(entry, ctx, false)
}

fn cancel_resuming(entry: &mut SessionEntry, ctx: &Ctx) -> Vec<Effect> {
    entry.link = Link::Detached;
    entry.live = false;
    entry.stop_unsettled = None;
    entry.pending_card_error = None;
    entry.view.streaming = false;
    entry.view.state = failed_state(&entry.view);
    stamp(entry, ctx.now);
    let mut effects = vec![Effect::Detach, Effect::Kill { for_stop: false }];
    effects.extend(abandon_resumed(entry, false));
    let (ours, held): (Vec<_>, Vec<_>) = std::mem::take(&mut entry.queued)
        .into_iter()
        .partition(|m| !m.delivered());
    entry.queued = held;
    if !ours.is_empty() {
        effects.push(Effect::Returned(ours));
    }
    effects.extend(settle_owed(entry));
    effects
}

fn end(entry: &mut SessionEntry, ctx: &Ctx, for_stop: bool) -> Vec<Effect> {
    if entry.link == Link::Resuming {
        return cancel_resuming(entry, ctx);
    }
    if entry.link == Link::Attached {
        entry.live = false;
        entry.stop_unsettled = None;
        entry.view.streaming = false;
        entry.view.state = SessionState::Killed;
        stamp(entry, ctx.now);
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

/// `openAuthPrompt`: the auth prompt nothing has answered yet, with no message since and no turn
/// running. A relaunch answers it only when it had nothing to resend (a goal's prompt).
pub fn open_auth_prompt(view: &SessionView) -> Option<&str> {
    if is_busy(view) {
        return None;
    }
    trailing_auth_prompt(view)
}

pub fn trailing_auth_prompt(view: &SessionView) -> Option<&str> {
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
                return (is_terminal(view.state) || view.state == SessionState::Starting)
                    .then_some(it.id.as_str());
            }
            _ => {}
        }
    }
    None
}

pub fn trailing_failed_start(view: &SessionView) -> Option<&str> {
    view.items
        .last()
        .filter(|it| {
            matches!(
                &it.kind,
                ItemKind::Exit {
                    outcome: ExitOutcome::SpawnFailed,
                    stderr_tail,
                    ..
                } if !is_auth_exit(stderr_tail)
            )
        })
        .map(|it| it.id.as_str())
}

pub fn open_failed_start(view: &SessionView) -> Option<&str> {
    if is_busy(view) {
        return None;
    }
    trailing_failed_start(view)
}

pub fn failed_first_message(view: &SessionView) -> Option<QueuedMessage> {
    trailing_failed_start(view)?;
    let ran = view.items.iter().any(|it| {
        matches!(
            it.kind,
            ItemKind::Assistant { .. } | ItemKind::Tool { .. } | ItemKind::Thinking { .. }
        )
    });
    if ran {
        return None;
    }
    view.items.iter().find_map(|it| match &it.kind {
        ItemKind::User {
            text,
            attachments,
            prompt_name,
            client_message_id,
            ..
        } => Some(QueuedMessage {
            client_message_id: client_message_id.clone(),
            ..QueuedMessage::new(text.clone(), attachments.clone(), prompt_name.clone())
        }),
        _ => None,
    })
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
                });
            }
            _ => {}
        }
    }
    None
}

/// `retryAfterSignIn`: relaunch so the harness reads the new login, then resend what the prompt
/// stopped; a goal sends its own next prompt.
pub fn retry_auth(entry: &mut SessionEntry) -> Vec<Effect> {
    if entry.link == Link::Resuming {
        return Vec::new();
    }
    // WHY: the server stops relaunching a harness that keeps failing to start until it is restarted.
    if open_auth_prompt(&entry.view).is_none() {
        return match open_failed_start(&entry.view) {
            Some(_) => restart(entry, Relaunch::default(), None),
            None => Vec::new(),
        };
    }
    let resend = message_stopped_by_auth(&entry.view.items)
        .filter(|m| m.prompt_name.as_deref() != Some(GOAL_PROMPT));
    restart(entry, Relaunch::default(), resend)
}

/// `restartSession`: a fresh harness on a fresh stream; `restarted` takes it from there.
pub(super) fn restart(
    entry: &mut SessionEntry,
    relaunch: Relaunch,
    resend: Option<QueuedMessage>,
) -> Vec<Effect> {
    // Its exit would land on the restarted view.
    let detach = (entry.link == Link::Attached).then_some(Effect::Detach);
    entry.link = Link::Resuming;
    entry.live = true;
    entry.pending_card_error = None;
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
    // WHY: the old harness's exit went to the stream this entry dropped.
    let (_, mut effects) = hand_back(entry, &HandBack::All, false);
    effects.extend(attached(entry, attach, replayed, ctx));
    effects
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
    match (entry.link, entry.live, in_place) {
        (Link::Attached, true, true) => vec![Effect::SetPermissionMode(mode)],
        (Link::Attached, true, false) => restart(entry, Relaunch::default(), None),
        (Link::Resuming, _, true) => owe(entry, Owed::Mode),
        (Link::Resuming, _, false) => owe(entry, Owed::Relaunch(Relaunch::default())),
        (Link::Detached, _, _) | (Link::Attached, false, _) => Vec::new(),
    }
}

/// `applyModel`: a live harness relaunches on the model, in `mode`; one coming up, once it is.
pub fn apply_model(
    entry: &mut SessionEntry,
    model: String,
    effort: Option<String>,
    mode: Option<PermissionMode>,
) -> Vec<Effect> {
    if entry.link == Link::Detached || (entry.link == Link::Attached && !entry.live) {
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
pub(super) fn settle_owed(entry: &mut SessionEntry) -> Vec<Effect> {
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
    entry.rewinding = entry.sync.as_ref().map(|s| s.reset_rev);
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
    reach: RewindReach,
    replayed: Vec<SessionFrame>,
    ctx: &Ctx,
) -> Vec<Effect> {
    let cut = (entry.view.items.iter().enumerate())
        .filter(|(_, it)| matches!(it.kind, ItemKind::User { .. }))
        .nth((user_turn as usize).saturating_sub(1))
        .map_or(entry.view.items.len(), |(i, _)| i);
    entry.view.truncate_items(cut);
    entry.applied_seq = (entry.view.items.iter().rev())
        .find_map(|it| it.seq)
        .unwrap_or(-1);
    // Only a live rewind keeps the harness its session grants were for.
    if reach != RewindReach::InPlace {
        entry.auto_allow.clear();
    }
    entry.held.clear();
    entry.reloading = false;
    entry.rewinding = None;
    entry.link = Link::Attached;
    entry.live = true;
    entry.view.streaming = false;
    entry.view.state = SessionState::Running;
    entry.view.pending_permission = None;
    entry.view.pending_question = None;
    entry.view.queued_questions.clear();
    for frame in &replayed {
        if let SessionFrame::Bare(event) | SessionFrame::Item(SessionStreamItem { event, .. }) =
            frame
            && let SessionEvent::Rewound {
                removed,
                taken_back,
                ..
            } = event
        {
            drop_removed(entry, removed);
            entry.view.taken_back.extend(taken_back.iter().cloned());
        }
    }
    let mut effects = settle_taken_back(entry);
    let waiting: Vec<QueuedMessage> = entry.queued.drain(..).map(|m| m.unsent()).collect();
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
    for frame in replayed {
        effects.extend(dispatch(entry, frame, ctx));
    }
    if !waiting.is_empty() {
        effects.push(Effect::Returned(waiting));
    }
    effects.extend(settle_owed(entry));
    // As in `attached`: a relaunch for a pick made meanwhile keeps the sends waiting.
    if entry.link != Link::Resuming {
        effects.extend(resolve(entry, Until::Resumed, ctx));
    }
    effects
}

/// The usable logins a harness's sign-in check found: claude's or codex's one, OpenCode's providers.
pub type Logins = std::collections::BTreeSet<String>;

/// `signedInSinceCard` keyed on the check's outcome: one retry per login gained while a card shows.
/// The first check sets the baseline, so a card shown already signed in (a rejected key) waits for
/// Retry, and a retry that fails again opens a new card on that baseline instead of looping.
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
