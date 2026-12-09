//! `serverAutoUpdate.ts`: an outdated server updates as soon as no agent is in progress on it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_client::hosts::{Host, Target};
use hyprlayer_client::provision::{self, HostServerState};
use hyprlayer_client::ssh::Ssh;
use hyprlayer_client::supervisor;
use hyprlayer_models::{Goal, GoalStatus, PtyAgent, PtyAgentState, Session, SessionState};

use super::domain::{LinkState, SERVER_OUTDATED};
use super::{Hosts, Swap};
use crate::features::terminal;

/// How soon after its agents finish an outdated server is found idle.
const POLL: Duration = Duration::from_secs(3);
/// A refused host is read over a new SSH connection each time, so less often.
const REFUSED_POLL: Duration = Duration::from_secs(30);
/// A server that comes back still outdated, or a failed install, must not be retried every poll.
pub const RETRY: Duration = Duration::from_secs(30 * 60);
/// A server not back by then is an outage.
pub const SETTLE: Duration = Duration::from_secs(30);
/// On in a packaged build; anywhere else only with this set: a dev build reads every rebuild as
/// outdated, and a drive-bridge release exe would restart whatever server it was pointed at.
const OPT_IN: &str = "HYPRLAYER_AUTO_UPDATE_SERVER";

pub struct AutoUpdate {
    pub enabled: bool,
    pub retry_after: Option<Instant>,
    checking: bool,
    refused_read: Option<Instant>,
    poll: Option<Task<()>>,
}

impl Default for AutoUpdate {
    fn default() -> Self {
        Self {
            enabled: cfg!(feature = "packaged") || std::env::var_os(OPT_IN).is_some(),
            retry_after: None,
            checking: false,
            refused_read: None,
            poll: None,
        }
    }
}

/// `serverOutdated` also flags a different dev build; only a released server is a real update.
pub fn is_release_pair(server_release: Option<&str>) -> bool {
    server_release.is_some_and(|r| !r.contains('+'))
}

/// The awaiting states hold a prompt the restart would drop.
fn held(session: &Session) -> bool {
    session.working
        || matches!(
            session.state,
            SessionState::Starting
                | SessionState::AwaitingPermission
                | SessionState::AwaitingQuestion
        )
}

/// A terminal agent dies with the server's PTYs, so any that is not between turns blocks the
/// update.
fn at_work(agent: &PtyAgent) -> bool {
    !matches!(agent.state, PtyAgentState::Idle | PtyAgentState::Exited)
}

/// No agent in progress. Scripts, plain shells and the user's own input do not count.
pub fn is_idle(sessions: &[Session], agents: &[PtyAgent], goals: &[Goal]) -> bool {
    !sessions.iter().any(held)
        && !agents.iter().any(at_work)
        && !goals.iter().any(|g| g.status == GoalStatus::Running)
}

/// Where an idle check reads from.
enum Probe {
    Connected(Arc<RpcClient>),
    /// A host below the minimum, which this app never connects to.
    Refused(Host),
}

impl Probe {
    /// The server's terminal agents if it is idle. A read that fails says nothing about what
    /// runs, so it counts as busy.
    async fn idle(&self, data: &Path, ssh: &Ssh) -> Option<Vec<PtyAgent>> {
        match self {
            Probe::Connected(client) => connected_idle(client).await.ok().flatten(),
            Probe::Refused(host) => supervisor::outdated_host_activity(host, data, ssh)
                .await
                .ok()
                .filter(|a| {
                    is_release_pair(a.server_release.as_deref())
                        && is_idle(&a.sessions, &a.pty_agents, &a.goals)
                })
                .map(|a| a.pty_agents),
        }
    }
}

async fn connected_idle(
    client: &RpcClient,
) -> Result<Option<Vec<PtyAgent>>, hyprlayer_proto::WireError> {
    let (active, agents, goals) = tokio::try_join!(
        client.list_active_sessions(),
        client.list_pty_agents(None),
        client.list_goals(None, true),
    )?;
    // Only a 0.9.6 server says a session between turns is waiting on a background task.
    let sessions: Vec<Session> = active
        .into_iter()
        .map(|a| Session {
            working: a.session.working || a.background_pending,
            ..a.session
        })
        .collect();
    Ok(is_idle(&sessions, &agents, &goals).then_some(agents))
}

/// The new server resumes the agents it cut off mid-turn; the idle ones are this app's to restart.
fn to_resume(agents: Vec<PtyAgent>) -> Vec<PtyAgent> {
    agents
        .into_iter()
        .filter(|a| a.hooked && a.state == PtyAgentState::Idle)
        .collect()
}

impl Hosts {
    /// Whether this server is outdated and eligible for idle auto-update polling.
    fn auto_poll_wanted(&self, cx: &gpui::App) -> bool {
        if !self.auto.enabled
            || self.updating
            || matches!(self.connection.read(cx).target(), Target::LocalProfile(_))
        {
            return false;
        }
        let Some(link) = self.link(cx) else {
            return false;
        };
        match link.state {
            LinkState::Connected => link.outdated && is_release_pair(link.release.as_deref()),
            LinkState::Failed => {
                link.host.is_some()
                    && (link.error.as_ref()).is_some_and(|e| e.code == SERVER_OUTDATED)
            }
            LinkState::Lost => false,
        }
    }

    /// Arms the auto-update poll only while `auto.enabled && outdated`; stops it immediately once
    /// the server is up to date, lost, or updating.
    pub(super) fn sync_auto_poll(&mut self, cx: &mut Context<Self>) {
        if !self.auto_poll_wanted(cx) {
            self.auto.poll = None;
            return;
        }
        if self.auto.poll.is_some() {
            return;
        }
        self.auto.poll = Some(cx.spawn(async move |this, cx| loop {
            let next_wait = match this.update(cx, |this, cx| {
                if !this.auto_poll_wanted(cx) {
                    this.auto.poll = None;
                    return None;
                }
                if let Some(until) = this.auto.retry_after {
                    let now = Instant::now();
                    if now < until {
                        return Some(until.saturating_duration_since(now));
                    }
                }
                this.tick(cx);
                let refused = this
                    .link(cx)
                    .is_some_and(|l| l.state == LinkState::Failed);
                Some(if refused { REFUSED_POLL } else { POLL })
            }) {
                Ok(Some(wait)) => wait,
                _ => return,
            };
            cx.background_executor().timer(next_wait).await;
        }));
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let busy = !self.auto.enabled
            || self.updating
            || self.auto.checking
            || self.auto.retry_after.is_some_and(|t| Instant::now() < t)
            // Another profile's server belongs to whoever started it, and nothing here respawns it.
            || matches!(self.connection.read(cx).target(), Target::LocalProfile(_));
        let Some(link) = self.link(cx).filter(|_| !busy) else {
            return;
        };
        if self.connection.read(cx).attempting() {
            return;
        }
        match link.state {
            LinkState::Connected if link.outdated && is_release_pair(link.release.as_deref()) => {
                if let Some(client) = self.connection.read(cx).client() {
                    self.update_when_idle(Probe::Connected(client), link.host, cx);
                }
            }
            LinkState::Failed => {
                let refused = (link.error.as_ref()).is_some_and(|e| e.code == SERVER_OUTDATED);
                let recent = (self.auto.refused_read).is_some_and(|at| at.elapsed() < REFUSED_POLL);
                if let Some(host) = link.host.filter(|_| refused && !recent) {
                    self.auto.refused_read = Some(Instant::now());
                    self.update_when_idle(Probe::Refused(host.clone()), Some(host), cx);
                }
            }
            LinkState::Connected | LinkState::Lost => {}
        }
    }

    /// Updates at the first check that finds no agent in progress. A host's download and upload
    /// take long enough for an agent to start, and leave its running server alone, so they go
    /// first and the check repeats before anything is stopped.
    fn update_when_idle(&mut self, probe: Probe, host: Option<Host>, cx: &mut Context<Self>) {
        self.auto.checking = true;
        let (data, ssh) = (
            self.data_dir.clone(),
            self.connection.read(cx).ssh().clone(),
        );
        let target = host.clone();
        let check = self.io.spawn(async move {
            let batch = ssh.batch();
            let Some(agents) = probe.idle(&data, &batch).await else {
                return Ok(None);
            };
            let Some(host) = target else {
                return Ok(Some(agents));
            };
            match provision::readiness(&host, &data, &batch).await {
                Ok(found) if found.state == HostServerState::Ready => Ok(Some(agents)),
                Ok(_) => {
                    provision::provision(&host, &data, |_| {}, &ssh).await?;
                    Ok::<_, AppError>(probe.idle(&data, &batch).await)
                }
                Err(_) => Ok(None),
            }
        });
        cx.spawn(async move |this, cx| {
            let checked = check.await;
            let _ = this.update(cx, |this, cx| {
                this.auto.checking = false;
                // The user may have moved to another server while this one was being read.
                let same = this.link(cx).is_some_and(|l| l.host == host);
                match checked {
                    Ok(Ok(Some(agents))) if same && this.auto.enabled => {
                        log::info!("no agent is in progress; updating the server");
                        this.swap_server(Swap::Update, false, Some(agents), cx);
                    }
                    Ok(Err(e)) => {
                        log::warn!("could not install the new server: {}", e.message);
                        this.auto.retry_after = Some(Instant::now() + RETRY);
                    }
                    _ => {}
                }
                this.sync_auto_poll(cx);
            });
        })
        .detach();
    }

    pub(super) fn hold_agents(&mut self, agents: Vec<PtyAgent>, cx: &mut Context<Self>) {
        self.swapped = to_resume(agents);
        terminal::hold_exits(self.swapped.iter().map(|a| a.terminal_id.clone()), cx);
    }

    /// Called on every connect; there is something to do only on the one after a swap.
    pub(super) fn resume_agents(&mut self, cx: &mut Context<Self>) {
        if self.swapped.is_empty() {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let before = std::mem::take(&mut self.swapped);
        let done = self
            .io
            .spawn(async move { supervisor::resume_swapped_agents(&client, &before).await });
        cx.spawn(async move |_, cx| {
            let resumed = match done.await {
                Ok(Ok(resumed)) => resumed,
                Ok(Err(e)) => {
                    log::warn!("terminal agents were not resumed: {}", e.message);
                    Vec::new()
                }
                Err(_) => Vec::new(),
            };
            cx.update(|cx| terminal::release_exits(resumed, cx));
        })
        .detach();
    }

    pub(super) fn give_up_agents(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.swapped).is_empty() {
            terminal::release_exits(Vec::new(), cx);
        }
    }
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
        assert!(is_idle(&[], &[], &[]));
        assert!(is_idle(
            &[session("running", false)],
            &[agent("idle"), agent("exited")],
            &[goal("paused"), goal("met")],
        ));
    }

    #[test]
    fn an_agent_at_work_or_waiting_on_the_user_holds_the_update() {
        for state in [
            "starting",
            "working",
            "awaiting_permission",
            "awaiting_question",
        ] {
            assert!(
                !is_idle(&[], &[agent("idle"), agent(state)], &[]),
                "{state}"
            );
        }
    }

    #[test]
    fn a_chat_mid_turn_starting_or_asking_holds_the_update() {
        for (state, working) in [
            ("running", true),
            ("starting", false),
            ("awaiting_permission", false),
            ("awaiting_question", false),
        ] {
            assert!(!is_idle(&[session(state, working)], &[], &[]), "{state}");
        }
    }

    #[test]
    fn only_idle_hooked_agents_are_resumed_after_the_swap() {
        let unhooked = PtyAgent {
            hooked: false,
            ..agent("idle")
        };
        let resumed = to_resume(vec![
            agent("idle"),
            agent("working"),
            agent("exited"),
            unhooked,
        ]);
        assert_eq!(resumed, [agent("idle")]);
    }

    #[test]
    fn a_running_goal_holds_the_update_between_its_turns() {
        assert!(!is_idle(
            &[session("running", false)],
            &[],
            &[goal("running")]
        ));
    }
}
