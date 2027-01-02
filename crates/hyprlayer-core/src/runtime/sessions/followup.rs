use hyprlayer_models::{CutBy, SessionEvent, TurnStatus};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::agent::{AgentDriver, Harness};
use crate::codex::CollabMode;
use crate::pipeline::{self, Stage};

use super::SessionActors;
use super::forwarder::RESERVATION_TTL;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Followup {
    ShipDescribe,
    CodexExecute(&'static str),
}

pub(crate) fn followup_for(
    harness: Harness,
    stage: Stage,
    bodies: &pipeline::ActionPromptBodies,
) -> Option<Followup> {
    if stage == Stage::Ship {
        return Some(Followup::ShipDescribe);
    }
    pipeline::phase_two(&crate::agent::support(harness).prompts, stage, bodies)
        .map(Followup::CodexExecute)
}

/// What a follow-up sends once its first turn has ended.
pub(crate) struct FollowupTurn {
    pub prompt: &'static str,
    pub collab_mode: Option<CollabMode>,
}

/// Waits for the first turn to end and says what to send next; sending is the caller's.
pub(crate) async fn await_followup(
    session_id: &str,
    driver: &dyn AgentDriver,
    actors: &SessionActors,
    rx: &mut broadcast::Receiver<SessionEvent>,
    followup: Followup,
) -> Option<FollowupTurn> {
    let mut cut_to_send = false;
    let mut next_opens_by: Option<Instant> = None;
    let (status, stopped) = loop {
        let event = match next_opens_by {
            Some(by) => match tokio::time::timeout_at(by, rx.recv()).await {
                Ok(event) => event,
                Err(_) => break (None, true),
            },
            None => rx.recv().await,
        };
        match event {
            Ok(SessionEvent::UserMessage { .. }) => next_opens_by = None,
            Ok(SessionEvent::TurnDone { turn_status, .. }) => {
                let interrupted =
                    turn_status.as_deref().map(TurnStatus::parse) == Some(TurnStatus::Interrupted);
                let sent_now = (interrupted || cut_to_send)
                    && actors.last_cut(session_id).await == Some(CutBy::SendNow);
                if interrupted && sent_now {
                    cut_to_send = true;
                    next_opens_by = Some(Instant::now() + RESERVATION_TTL);
                    continue;
                }
                break (turn_status, cut_to_send && !sent_now);
            }
            Ok(SessionEvent::Exited { .. }) => {
                tracing::info!(
                    "session {session_id}: exited before its first turn ended; no follow-up"
                );
                return None;
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(
                    "session {session_id}: follow-up abandoned after missing {n} events"
                );
                if matches!(followup, Followup::CodexExecute(_)) {
                    driver.set_collab_mode(Some(CollabMode::Default));
                }
                return None;
            }
            Err(broadcast::error::RecvError::Closed) => return None,
            Ok(_) => {}
        }
    };
    let completed =
        !stopped && status.as_deref().map(TurnStatus::parse) == Some(TurnStatus::Completed);
    match followup {
        Followup::ShipDescribe => {
            if !completed {
                tracing::info!(
                    "session {session_id}: the ship turn ended with status {status:?}; no describe follow-up"
                );
                return None;
            }
            tracing::info!("session {session_id}: sending the ship describe follow-up");
            Some(FollowupTurn {
                prompt: pipeline::SHIP_DESCRIBE_PROMPT,
                collab_mode: None,
            })
        }
        Followup::CodexExecute(prompt) => {
            // Destructive follow-up: only after a cleanly completed review turn.
            // Codex reports a Stop as "interrupted" (verified on 0.149.1), but an
            // absent or unrecognised status must fail safe too, so this requires
            // an exact Completed rather than excluding the statuses we know.
            if !completed {
                tracing::info!(
                    "session {session_id}: phase one ended with status {status:?}; phase two skipped"
                );
                // Plan mode is sticky: the user's next turn would run in it too.
                driver.set_collab_mode(Some(CollabMode::Default));
                return None;
            }
            let observed = driver.observed_collab_mode();
            if observed.as_deref() != Some("plan") {
                tracing::warn!(
                    "session {session_id}: codex never confirmed plan mode for phase one \
                     (observed {observed:?}); its questions had no card to answer them"
                );
            }
            tracing::info!("session {session_id}: starting phase two");
            Some(FollowupTurn {
                prompt,
                collab_mode: Some(CollabMode::Default),
            })
        }
    }
}
