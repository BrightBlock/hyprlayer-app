//! `goalNotice` (`lib/domain/goals.ts`): the one notification a goal's transition earns.

use hyprlayer_models::{GoalEndReason, GoalPauseReason, GoalStatus, GoalStep};

/// The `GoalChanged` fields a notice reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub status: GoalStatus,
    pub step: Option<GoalStep>,
    pub pause_reason: Option<GoalPauseReason>,
    pub end_reason: Option<GoalEndReason>,
    pub reason: Option<String>,
}

/// `GOAL_PAUSE_REASON_LABEL`.
fn pause_label(reason: GoalPauseReason) -> &'static str {
    match reason {
        GoalPauseReason::User => "paused by you",
        GoalPauseReason::NeedsHuman => "a decision is needed",
        GoalPauseReason::TurnFailures => "turns kept failing",
        GoalPauseReason::HarnessCrashes => "the agent kept crashing",
        GoalPauseReason::RestartLoop => "restarts made no progress",
        GoalPauseReason::RelaunchFailed => "the session could not relaunch",
    }
}

/// `GOAL_END_REASON_LABEL`.
fn end_label(reason: GoalEndReason) -> &'static str {
    match reason {
        GoalEndReason::ChecksPassed => "checks passed",
        GoalEndReason::IterationLimit => "iteration limit",
        GoalEndReason::BudgetLimit => "budget limit",
        GoalEndReason::TokenLimit => "token limit",
        GoalEndReason::TimeLimit => "time limit",
        GoalEndReason::Stalled => "no progress",
        GoalEndReason::ChecksBroken => "checks broken",
        GoalEndReason::StoppedByUser => "stopped by you",
        GoalEndReason::SessionEnded => "session ended",
        GoalEndReason::WorkstreamArchived => "workstream archived",
    }
}

/// An ended goal sends no more changes.
pub fn ended(status: GoalStatus) -> bool {
    matches!(
        status,
        GoalStatus::Met | GoalStatus::Exhausted | GoalStatus::Failed | GoalStatus::Stopped
    )
}

/// `goalNotice`: the title and body for `next` after `prev`, if it earns one.
pub fn notice(prev: Option<&Change>, next: &Change) -> Option<(String, String)> {
    let entered = prev.map(|p| p.status) != Some(next.status);
    let reason = next.reason.clone().unwrap_or_default();
    match next.status {
        GoalStatus::Met if entered => Some(("Goal met".into(), reason)),
        GoalStatus::Exhausted if entered => Some((
            "Goal stopped at its limit".into(),
            next.end_reason.map(end_label).unwrap_or_default().into(),
        )),
        GoalStatus::Failed if entered => {
            let why = next.end_reason.map_or("unknown", end_label);
            Some((format!("Goal failed: {why}"), reason))
        }
        GoalStatus::Paused => {
            let pause = next.pause_reason.filter(|r| *r != GoalPauseReason::User)?;
            let same = !entered && prev.and_then(|p| p.pause_reason) == Some(pause);
            (!same).then(|| (format!("Goal needs you: {}", pause_label(pause)), reason))
        }
        GoalStatus::Running
            if next.step == Some(GoalStep::Waiting)
                && (entered || prev.and_then(|p| p.step) != Some(GoalStep::Waiting)) =>
        {
            Some(("Goal needs you".into(), reason))
        }
        _ => None,
    }
}
