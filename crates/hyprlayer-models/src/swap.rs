//! When a server may be stopped and replaced without asking: the desktop's auto-update reads
//! it before it asks, and the server reads it again under its admission gate before it stops.

use crate::{Goal, GoalStatus, PtyAgent, PtyAgentState, Session, SessionState};

/// The awaiting states hold a prompt the restart would drop. `working` includes a session
/// between turns with a background task still open.
fn held(session: &Session) -> bool {
    session.working
        || matches!(
            session.state,
            SessionState::Starting
                | SessionState::AwaitingPermission
                | SessionState::AwaitingQuestion
        )
}

/// A terminal agent dies with the server's PTYs, so any that is not between turns holds it.
fn at_work(agent: &PtyAgent) -> bool {
    !matches!(agent.state, PtyAgentState::Idle | PtyAgentState::Exited)
}

/// No agent in progress. Scripts, plain shells and the user's own input do not count.
pub fn idle_for_swap(sessions: &[Session], agents: &[PtyAgent], goals: &[Goal]) -> bool {
    !sessions.iter().any(held)
        && !agents.iter().any(at_work)
        && !goals.iter().any(|g| g.status == GoalStatus::Running)
}
