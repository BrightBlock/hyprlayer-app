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

use super::display::{end_label, pause_label};

impl Change {
    pub fn asks(&self) -> bool {
        self.status == GoalStatus::Running && self.step == Some(GoalStep::Waiting)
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
        GoalStatus::Running if next.asks() && !prev.is_some_and(Change::asks) => {
            Some(("Goal needs an answer".into(), reason))
        }
        _ => None,
    }
}
