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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(state: &str) -> PtyAgent {
        serde_json::from_value(json!({
            "terminalId": "t",
            "workstreamId": "w",
            "engineId": "claude",
            "state": state,
        }))
        .expect("a listed agent")
    }

    fn session(state: &str, working: bool) -> Session {
        serde_json::from_value(json!({
            "id": "s",
            "workstreamId": "w",
            "stage": "implement",
            "harness": "claude",
            "cwd": "/tmp",
            "state": state,
            "startedAt": 0.0,
            "working": working,
        }))
        .expect("a listed session")
    }

    fn goal(status: &str) -> Goal {
        serde_json::from_value(json!({
            "id": "g",
            "sessionId": "s",
            "workstreamId": "w",
            "condition": "done",
            "workPrompt": "do it",
            "source": "composer",
            "checks": [],
            "limits": { "maxIterations": 1, "maxActiveSecs": 60 },
            "status": status,
            "iteration": 0,
            "spentCostUsd": 0.0,
            "spentTokens": 0,
            "activeMs": 0,
            "startedAt": 0.0,
            "updatedAt": 0.0,
        }))
        .expect("a listed goal")
    }

    #[test]
    fn agents_between_turns_or_gone_leave_the_server_idle() {
        assert!(idle_for_swap(&[], &[], &[]));
        assert!(idle_for_swap(
            &[session("running", false)],
            &[agent("idle"), agent("exited")],
            &[goal("paused"), goal("met")],
        ));
    }

    #[test]
    fn an_agent_at_work_or_waiting_on_the_user_holds_the_swap() {
        for state in [
            "starting",
            "working",
            "awaiting_permission",
            "awaiting_question",
        ] {
            assert!(
                !idle_for_swap(&[], &[agent("idle"), agent(state)], &[]),
                "{state}"
            );
        }
    }

    #[test]
    fn a_chat_mid_turn_starting_or_asking_holds_the_swap() {
        for (state, working) in [
            ("running", true),
            ("starting", false),
            ("awaiting_permission", false),
            ("awaiting_question", false),
        ] {
            assert!(
                !idle_for_swap(&[session(state, working)], &[], &[]),
                "{state}"
            );
        }
    }

    #[test]
    fn a_running_goal_holds_the_swap_between_its_turns() {
        assert!(!idle_for_swap(
            &[session("running", false)],
            &[],
            &[goal("running")]
        ));
    }
}
