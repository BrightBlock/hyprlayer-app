use hyprlayer_models::{
    GoalBrief, GoalPauseReason, GoalStatus, GoalStep, MergeEntry, MergeEntryState, MergeLine,
    MergeLineState, PtyAgent, PtyAgentState, Session, SessionState,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Review,
    Background,
    Error,
    Working,
    NeedsYou,
}

impl Activity {
    pub fn running(self) -> bool {
        matches!(self, Self::Working | Self::Background)
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::Review => 1,
            Self::Background => 2,
            Self::Working => 3,
            Self::Error => 4,
            Self::NeedsYou => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Background => "background",
            Self::Error => "error",
            Self::Working => "working",
            Self::NeedsYou => "needs-you",
        }
    }
}

pub fn goal_activity(brief: Option<&GoalBrief>) -> Option<Activity> {
    let brief = brief?;
    match brief.status {
        GoalStatus::Running if brief.step == Some(GoalStep::Waiting) => Some(Activity::NeedsYou),
        GoalStatus::Running => Some(Activity::Working),
        GoalStatus::Paused => brief
            .pause_reason
            .filter(|r| *r != GoalPauseReason::User)
            .map(|_| Activity::NeedsYou),
        GoalStatus::Met => Some(Activity::Review),
        _ => None,
    }
}

pub fn registry_activity(session: &Session) -> Option<Activity> {
    goal_activity(session.goal.as_ref()).or(match session.state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        SessionState::Starting => Some(Activity::Working),
        _ if session.working => Some(Activity::Working),
        _ => None,
    })
}

pub fn pty_activity(state: PtyAgentState) -> Option<Activity> {
    match state {
        PtyAgentState::Working => Some(Activity::Working),
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        PtyAgentState::Idle | PtyAgentState::Starting | PtyAgentState::Exited => None,
    }
}

pub fn stale_lead(sitting: Option<&str>, is_lead: bool, id: &str) -> bool {
    is_lead && sitting.is_some_and(|seat| seat != id)
}

pub fn server_activity<'a>(
    sessions: impl IntoIterator<Item = &'a Session>,
    pty: &[PtyAgent],
    workstream: &str,
    sitting_lead: Option<&str>,
) -> Option<Activity> {
    let registry = sessions
        .into_iter()
        .filter(|s| s.workstream_id == workstream && !stale_lead(sitting_lead, s.lead, &s.id))
        .filter_map(registry_activity)
        .max();
    let pty = pty
        .iter()
        .filter(|a| a.hooked && a.workstream_id == workstream)
        .filter_map(|a| pty_activity(a.state))
        .max();
    registry.max(pty)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeUserNeed {
    Ok,
    Stopped,
}

pub fn entry_needs_ok(entry: &MergeEntry) -> bool {
    matches!(entry.state, MergeEntryState::NeedsOk { .. })
}

pub fn merge_entry_needs_user(
    line: &MergeLine,
    entry: &MergeEntry,
    in_line: bool,
    entry_idx: usize,
) -> Option<MergeUserNeed> {
    if !in_line {
        return None;
    }
    if entry_needs_ok(entry) {
        return Some(MergeUserNeed::Ok);
    }
    if entry_idx == 0 && matches!(line.state, MergeLineState::Stopped { .. }) {
        return Some(MergeUserNeed::Stopped);
    }
    None
}
