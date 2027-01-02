//! Agents starting, waiting on and messaging composer sessions and PTY agents.

use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::{
    AgentCaller, AgentControlLevel, ClientRef, Goal, Harness, MessageDelivery, PermissionMode,
    PtyAgent, PtyAgentState, PtyFirstPrompt, PtyLaunchSession, RuntimeEvent, SessionEvent,
    SessionOrigin, SpawnPtyAgentRequest, SpawnSessionRequest, SpawnedAgent, UiRequest, WaitOutcome,
    WaitUntil, WorkstreamStatus,
};
use tokio::sync::OwnedMutexGuard;
use tokio::time::Instant;

use super::antigravity;
use super::notices::{Awaiting, ChildTurn, Cut};
use super::pty_agents::{ANTIGRAVITY_ENGINE, PtyAgents, PtySnapshot, asking, hookable};
use super::pty_controls::{self, POLL as REPAINT_POLL, Paste, SCREEN_WAIT, composing, covered};
use super::resume::{ResumeCause, Resumed};
use super::{AgentControlService, AgentIdentity, blocking, denied, in_project};
use crate::agent::AgentDriver;
use crate::capability::launch_policy;
use crate::claude::driver::permission_mode_flag;
use crate::error::{CoreError, Result};
use crate::pipeline::{self, Stage};
use crate::runtime::goals::{GoalTarget, StartGoalRequest};
use crate::runtime::sessions::goal_loop::{Watch, is_idle};
use crate::runtime::sessions::{
    MessageSender, SendContext, SessionLineage, StartStageSessionRequest,
};
use crate::runtime::terminals::{CloseTerminalRequest, LaunchAgentRequest, PtyLineage};
use crate::store::{PtyAgentRow, Session, Workstream, now_ms};
use crate::terminal::{PtySession, RingReader, engines, text};

/// A wait's caller may be gone; the request task still runs to its end, so the end is bounded.
const WAIT_CAP: Duration = Duration::from_secs(600);
const STALL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);
/// A spawned PTY has no window yet: it takes the size a desktop last fitted an agent tab to, so
/// opening its tab resizes nothing. claude reprints its whole transcript on a resize and leaves the
/// old width's copy in scrollback. This is the size before any desktop has fitted one.
pub(super) const SPAWN_COLS: u16 = 120;
pub(super) const SPAWN_ROWS: u16 = 32;
/// Answers to an engine's folder-trust prompt before it is left to a person.
const TRUST_TRIES: u32 = 3;
/// A first prompt still waiting on its TUI counts as owed this long past each check.
pub(super) const PROMPT_WAIT: Duration = Duration::from_secs(60);
/// An unhooked TUI reports no ready state; this much quiet output stands in for one.
const PROMPT_QUIET: Duration = Duration::from_secs(3);
/// A paste the TUI swallowed never submits; past this a wait stops counting it as pending.
pub(super) const PROMPT_ACK: Duration = Duration::from_secs(10);
/// The TUI must see the paste end before the Enter, or the Enter joins the paste.
const PASTE_SETTLE: Duration = Duration::from_millis(100);
const INTERRUPT_SETTLE: Duration = Duration::from_secs(10);
/// Apart enough that the TUI reads two Esc keys, not one escape sequence.
const ESC_GAP: Duration = Duration::from_millis(500);
const READ_LINES_CAP: u32 = 500;

/// What a spawn may start, once every refusal has been ruled out.
pub struct SpawnCheck {
    pub workstream: Workstream,
    pub harness: Option<Harness>,
    pub permission_mode: PermissionMode,
    /// The child's depth.
    pub depth: u32,
    pub lineage: SessionLineage,
    _admission: Admission,
}

/// Held until the child is live, so the caller's next spawn counts it and a Lead switch moves it.
pub(super) struct Admission {
    _seat: Option<OwnedMutexGuard<()>>,
    _slot: OwnedMutexGuard<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Observed {
    Working,
    NeedsYou,
    Idle,
    Exited,
}

impl Observed {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Observed::Working => "working",
            Observed::NeedsYou => "needs_you",
            Observed::Idle => "idle",
            Observed::Exited => "exited",
        }
    }

    /// A wait stops at its state or any later one: an asking child never reaches idle on its own.
    pub(super) fn reaches(self, until: WaitUntil) -> bool {
        match until {
            WaitUntil::Idle => self != Observed::Working,
            WaitUntil::NeedsYou => matches!(self, Observed::NeedsYou | Observed::Exited),
            WaitUntil::Exited => self == Observed::Exited,
        }
    }
}

/// Only claude's launch applies a stage's guardrails; codex's sandbox posture is the session's.
fn carries_stage(engine_id: &str, stage: Stage) -> bool {
    stage == Stage::General
        || crate::agent::terminal_by_engine(engine_id).is_some_and(|(_, t)| t.carries_stage)
}

struct PtyChild {
    workstream_id: String,
    engine_id: String,
    /// Set when the child runs a stage: its prompt is composed and sent with the launch.
    stage: Option<Stage>,
    attached_docs: Vec<String>,
    prompt: Option<String>,
    /// `None` takes the caller's own.
    permission_mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    title: Option<String>,
    /// An unhooked TUI the caller may not type into yields no agent rather than a refusal.
    session_fallback: bool,
}

pub(super) struct LastTurn {
    pub(super) asking: bool,
    pub(super) reply: Option<String>,
}

impl AgentControlService<'_> {
    /// Every refusal a spawn can meet, run before anything is written: level, project, a Lead's own
    /// workstream, docs, depth, children, escalation.
    pub async fn check_spawn(
        &self,
        identity: &AgentIdentity,
        workstream_id: &str,
        stage: Stage,
        harness: Option<Harness>,
        permission_mode: Option<PermissionMode>,
        attached_docs: &[String],
    ) -> Result<SpawnCheck> {
        self.require_full(identity).await?;
        let workstream = self.runtime.workstreams().find(workstream_id).await?;
        in_project(identity, &workstream.project_path)?;
        if identity.lead && workstream.id == identity.workstream_id {
            return Err(CoreError::LeadOwnWorkstream);
        }
        // An Implement or Validate start activates the plans it attaches, which writes them.
        let activates = matches!(stage, Stage::Implement | Stage::Validate);
        for doc in attached_docs {
            self.check_doc(identity, doc, activates).await?;
        }
        let limits = self.runtime.settings.get().await.agent_control;
        let depth = identity.depth.saturating_add(1);
        if depth > limits.max_depth {
            return Err(CoreError::AgentLimitReached {
                detail: format!(
                    "a child would be {depth} agents deep, past the Max depth of {}",
                    limits.max_depth
                ),
            });
        }
        let seat = self.hold_lead_seat(&identity.caller).await?;
        let admission = self
            .admit_child(seat, &identity.caller, "this agent")
            .await?;
        let own = self
            .mode_of(identity)
            .await
            .unwrap_or(PermissionMode::Default);
        let permission_mode = permission_mode.unwrap_or(own);
        if rank(permission_mode) > rank(own) {
            return Err(denied(&format!(
                "a child cannot run in {} mode, above this agent's own {}",
                mode_name(permission_mode),
                mode_name(own)
            )));
        }
        // A stage's pre-approved tools run unasked whatever the mode, so they must not widen the caller's.
        // A Lead hands out stage work it cannot do itself, so its children get their stage's lists.
        let lead = identity.lead && limits.lead().enabled;
        if own != PermissionMode::BypassPermissions && !lead {
            let own_stage = self.caller_stage(identity).await;
            if !pipeline::pre_approves_within(stage, own_stage) {
                return Err(denied(&format!(
                    "a child cannot run the {} stage, which pre-approves tools this agent's {} stage does not",
                    stage.as_str(),
                    own_stage.as_str()
                )));
            }
        }
        let (parent_session_id, parent_terminal) = match &identity.caller {
            AgentCaller::Session { session_id } => (Some(session_id.clone()), None),
            AgentCaller::Terminal { terminal_id } => (None, Some((terminal_id.clone(), depth))),
        };
        Ok(SpawnCheck {
            workstream,
            harness: harness.or(identity.harness),
            permission_mode,
            depth,
            lineage: SessionLineage {
                origin: SessionOrigin::Agent,
                parent_session_id,
                parent_terminal,
                lead: false,
                takes_over: None,
            },
            _admission: admission,
        })
    }

    pub(super) async fn admit_child(
        &self,
        seat: Option<OwnedMutexGuard<()>>,
        parent: &AgentCaller,
        whose: &str,
    ) -> Result<Admission> {
        let slot = self.runtime.agent_spawn_locks.acquire(parent.id()).await;
        let control = self.runtime.settings.get().await.agent_control;
        let lead = control.lead();
        let (max, which) = if lead.enabled && self.is_lead(parent).await {
            (lead.max_live_children, "the Lead's Max live agents")
        } else {
            (control.max_live_children, "the Max live agents")
        };
        let live = self.live_children(parent).await?;
        if live >= max as usize {
            return Err(CoreError::AgentLimitReached {
                detail: format!("{whose} already has {live} live children, {which}"),
            });
        }
        Ok(Admission {
            _seat: seat,
            _slot: slot,
        })
    }

    /// Reviving an exited spawned session takes a live slot from whoever spawned it.
    async fn admit_revive(
        &self,
        asker: Option<&AgentCaller>,
        target: &Session,
    ) -> Result<Option<Admission>> {
        Ok(match self.spawner_of(target) {
            Some(parent) if asker == Some(&parent) => {
                let seat = self.hold_lead_seat(&parent).await?;
                Some(self.admit_child(seat, &parent, "this agent").await?)
            }
            Some(parent) => {
                let seat = self.hold_lead_of(&parent).await?;
                Some(
                    self.admit_child(seat, &parent, "the agent that spawned it")
                        .await?,
                )
            }
            None => None,
        })
    }

    fn spawner_of(&self, target: &Session) -> Option<AgentCaller> {
        self.runtime
            .agent_links
            .get(&target.id)
            .map(|link| link.parent)
            .or_else(|| {
                target.spawn_parent().map(|id| AgentCaller::Session {
                    session_id: id.to_string(),
                })
            })
    }

    pub(super) async fn revive(&self, asker: Option<&AgentCaller>, session_id: &str) -> Result<()> {
        if self.runtime.child_notices.is_server_stopping() {
            return Err(denied("the server is stopping"));
        }
        let target = self
            .runtime
            .sessions()
            .get(session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
        let _slot = self.admit_revive(asker, &target).await?;
        self.revive_session(session_id).await
    }

    pub(crate) async fn revive_for_held(&self, session_id: &str) -> Result<()> {
        match self.runtime.settings.get().await.agent_control.level {
            AgentControlLevel::Off => Err(denied("agent control is off")),
            _ => self.revive(None, session_id).await,
        }
    }

    // WHY: a harness on its way out refuses a message before the registry lets go of it.
    pub(super) async fn past_exit(&self, session_id: &str, leaving: Option<Arc<dyn AgentDriver>>) {
        let Some(leaving) = leaving else { return };
        let sessions = self.runtime.sessions();
        tokio::select! {
            _ = sessions.await_exit(session_id, &leaving) => {}
            () = self.runtime.child_notices.server_stopping() => {}
        }
    }

    async fn send_past_exit(
        &self,
        asker: &AgentCaller,
        session_id: &str,
        text: &str,
        ctx: SendContext,
    ) -> Result<()> {
        let sessions = self.runtime.sessions();
        let driver = sessions.live_driver(session_id).await;
        let sent = sessions
            .send(session_id, text, &[], None, None, ctx.clone())
            .await;
        if !matches!(sent, Err(CoreError::SessionNotFound { .. })) {
            return sent;
        }
        self.past_exit(session_id, driver).await;
        self.revive(Some(asker), session_id).await?;
        sessions.send(session_id, text, &[], None, None, ctx).await
    }

    /// A child that names no model runs the user's default for its harness, as a new chat does;
    /// an engine with no composer harness keeps its own.
    async fn child_model(&self, asked: Option<String>, harness: Option<Harness>) -> Option<String> {
        if asked.is_some() {
            return asked;
        }
        let providers = self.runtime.settings.get().await.providers;
        harness.and_then(|h| providers.default_model(h))
    }

    async fn is_lead(&self, caller: &AgentCaller) -> bool {
        let AgentCaller::Session { session_id } = caller else {
            return false;
        };
        matches!(self.runtime.sessions().get(session_id).await, Ok(Some(session)) if session.lead)
    }

    /// A session caller's own stage; a terminal, or an unreadable row, counts as General.
    async fn caller_stage(&self, identity: &AgentIdentity) -> Stage {
        let AgentCaller::Session { session_id } = &identity.caller else {
            return Stage::General;
        };
        match self.runtime.sessions().get(session_id).await {
            Ok(Some(session)) => session.stage,
            _ => Stage::General,
        }
    }

    /// Starts a composer session for the caller with no stream; every attached desktop opens it in the background.
    pub async fn spawn_session(
        &self,
        identity: &AgentIdentity,
        request: SpawnSessionRequest,
    ) -> Result<Session> {
        self.check_not_protected(identity, "spawn an agent").await?;
        let SpawnSessionRequest {
            workstream_id,
            stage,
            prompt,
            harness,
            model,
            effort,
            permission_mode,
            attached_docs,
            title,
        } = request;
        let stage = stage.unwrap_or(Stage::General);
        let check = self
            .check_spawn(
                identity,
                &workstream_id,
                stage,
                harness,
                permission_mode,
                &attached_docs,
            )
            .await?;
        let model = self
            .child_model(model, Some(check.harness.unwrap_or_default()))
            .await;
        self.hand_off_lead_worktree(&check.workstream).await?;
        let label = self.caller_label(identity).await;
        let sessions = self.runtime.sessions();
        let started = sessions
            .prepare_start_with(
                StartStageSessionRequest {
                    workstream: check.workstream,
                    stage,
                    input: prompt,
                    attached_docs,
                    harness: check.harness,
                    model: model.clone(),
                    effort: effort.clone(),
                    // Never `None`: a stage's own default can outrank the caller.
                    permission_mode: Some(check.permission_mode),
                    prompt_name: None,
                    client_message_id: None,
                    parent_session_id: None,
                    agent_key: None,
                    allow_network: false,
                },
                check.lineage,
            )
            .await?;
        let session = started.session;
        let mut launch = started.launch;
        launch.frame_prompt(&header(identity, &label), &spawner_note(identity, &label));
        sessions
            .start_detached(launch, Some(author(identity, label)))
            .await?;
        if title.is_some()
            && let Err(e) = sessions.set_title(&session.id, title).await
        {
            tracing::warn!("session {}: its title was not set: {e}", session.id);
        }
        // The launched mode, not the asked one: the launch policy may have resolved it differently.
        let launched = sessions.permission_mode(&session.id).await;
        let _ = self.runtime.events.send(RuntimeEvent::UiRequested {
            request: UiRequest::OpenSessionTab {
                workstream_id: session.workstream_id.clone(),
                session_id: session.id.clone(),
                focus: false,
                permission_mode: launched.or(Some(check.permission_mode)),
                model,
                effort,
            },
        });
        Ok(sessions.get(&session.id).await?.unwrap_or(session))
    }

    /// Returns once the session reaches `until`, stalls, or the timeout (at most 600 s) passes.
    pub async fn wait_session(
        &self,
        identity: &AgentIdentity,
        session_id: &str,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<WaitOutcome> {
        self.check_session(identity, session_id).await?;
        let awaiting = self
            .runtime
            .child_notices
            .awaiting(session_id, identity.caller.id());
        let waited = self.wait_session_until(session_id, until, timeout_ms).await;
        handed_over(awaiting, waited)
    }

    async fn wait_session_until(
        &self,
        session_id: &str,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<(WaitOutcome, ChildTurn)> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.into()).min(WAIT_CAP);
        let actors = self.runtime.session_actors.clone();
        // Lost or ended, the watch only stops waking the loop early; the poll still runs.
        let mut watch = Watch::attach(actors.clone(), session_id).await.ok();
        let mut asking = self.last_turn(session_id).await?.asking;
        let rev_of = async || actors.rev_state(session_id, None).await.map(|s| s.rev);
        let mut rev = rev_of().await;
        let mut moved = Instant::now();
        loop {
            let looked = ChildTurn::Opened(now_ms());
            let observed = self.observe(session_id, asking).await;
            let outcome = async |stalled, timed_out| {
                self.outcome(session_id, observed, stalled, timed_out)
                    .await
                    .map(|outcome| (outcome, looked))
            };
            if observed.reaches(until) {
                return outcome(false, false).await;
            }
            let now = rev_of().await;
            if now != rev {
                rev = now;
                moved = Instant::now();
            } else if observed != Observed::Working && moved.elapsed() >= STALL {
                return outcome(true, false).await;
            }
            if Instant::now() >= deadline {
                return outcome(false, true).await;
            }
            let tick = tokio::time::sleep(POLL);
            let ended = match watch.as_mut() {
                Some(w) => tokio::select! {
                    event = w.next() => match event {
                        Some(event) => {
                            asking = asks_after(asking, &event);
                            false
                        }
                        None => true,
                    },
                    () = tick => false,
                },
                None => {
                    tick.await;
                    false
                }
            };
            if ended {
                watch = None;
            }
        }
    }

    /// An attributed, headed turn into a session in the caller's project; hop-counted once delivered,
    /// unless a Lead sends it to an agent it spawned, or an agent reports to the session that spawned it.
    pub async fn send_message(
        &self,
        identity: &AgentIdentity,
        session_id: &str,
        text: &str,
        interrupt: bool,
    ) -> Result<MessageDelivery> {
        self.require_full(identity).await?;
        let sessions = self.runtime.sessions();
        let target = sessions
            .get(session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
        self.check_workstream(identity, &target.workstream_id)
            .await?;
        self.check_can_hand_work_to_session(identity, session_id)
            .await?;
        self.check_message_rank(identity, &target).await?;
        let to_spawner = matches!(&identity.parent, Some(AgentCaller::Session { session_id: p }) if p == session_id);
        let counted = !(to_spawner
            || identity.lead
                && self
                    .check_descendant(identity, session_id, false)
                    .await
                    .is_ok());
        if counted {
            let agent = AgentCaller::Session {
                session_id: session_id.to_string(),
            };
            self.admit_hop(&agent, &target.workstream_id, &agent_label(&target))
                .await?;
        }
        if !sessions.is_live(session_id).await {
            self.revive(Some(&identity.caller), session_id).await?;
        }
        let interrupted = interrupt && !is_idle(&self.runtime.session_actors, session_id).await;
        if interrupted {
            match self.cut(&identity.caller, session_id, Cut::Interrupt).await {
                Err(CoreError::SessionNotFound { .. }) => {}
                cut => cut?,
            }
            let deadline = Instant::now() + INTERRUPT_SETTLE;
            while !is_idle(&self.runtime.session_actors, session_id).await
                && Instant::now() < deadline
            {
                tokio::time::sleep(POLL).await;
            }
        } else if interrupt {
            self.halting(session_id, &identity.caller).await;
        }
        let label = self.caller_label(identity).await;
        let text = pipeline::headed(&header(identity, &label), text);
        let ctx = SendContext {
            author: Some(author(identity, label)),
            sender: Some(MessageSender {
                caller: identity.caller.clone(),
                project_path: identity.project_path.clone(),
            }),
            ..SendContext::default()
        };
        self.send_past_exit(&identity.caller, session_id, &text, ctx)
            .await?;
        if counted {
            self.record_hop(session_id).await;
        }
        Ok(match interrupted {
            true => MessageDelivery::Interrupted,
            false => MessageDelivery::Sent,
        })
    }

    /// Resumes an exited session in place so a message can reach it.
    pub(super) async fn revive_session(&self, session_id: &str) -> Result<()> {
        let sessions = self.runtime.sessions();
        let found = async || {
            sessions
                .get(session_id)
                .await?
                .ok_or_else(|| CoreError::SessionNotFound {
                    session_id: session_id.to_string(),
                })
        };
        let workstream = self
            .runtime
            .workstreams()
            .find(&found().await?.workstream_id)
            .await?;
        if workstream.status == WorkstreamStatus::Archived {
            return Err(denied("that session's workstream is archived"));
        }
        let op = sessions.op_lock(session_id).await;
        let guard = op.lock().await;
        let session = found().await?;
        if session.archived_at.is_some() {
            return Err(denied("that session is archived"));
        }
        if session.provider_session_id.is_none() {
            return Err(denied(
                "that session never started a conversation to resume",
            ));
        }
        self.refuse_person_stopped(session_id).await?;
        sessions
            .resume_if_exited_held(session, workstream.project_path, &guard)
            .await?;
        Ok(())
    }

    async fn refuse_person_stopped(&self, session_id: &str) -> Result<()> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        match blocking(move || db.session_person_stopped(&id)).await? {
            true => Err(denied(
                "a person stopped that session; only they can resume it",
            )),
            false => Ok(()),
        }
    }

    /// A message steers its target, so one running above the caller must be the caller's own child.
    async fn check_message_rank(&self, identity: &AgentIdentity, target: &Session) -> Result<()> {
        let own = self
            .mode_of(identity)
            .await
            .unwrap_or(PermissionMode::Default);
        let theirs = match self
            .runtime
            .session_registry
            .permission_mode(&target.id)
            .await
        {
            Some(mode) => mode,
            None => launch_policy(
                target.harness,
                target.stage,
                target.requested_permission_mode,
            )
            .permission_mode(),
        };
        if rank(theirs) <= rank(own)
            || self
                .check_descendant(identity, &target.id, false)
                .await
                .is_ok()
        {
            return Ok(());
        }
        Err(denied(&format!(
            "that session runs in {} mode, which outranks this agent's {}",
            mode_name(theirs),
            mode_name(own)
        )))
    }

    /// A composer session, or a PTY agent in the default engine when app actions open there.
    pub async fn spawn_agent(
        &self,
        identity: &AgentIdentity,
        request: SpawnSessionRequest,
    ) -> Result<SpawnedAgent> {
        self.check_not_protected(identity, "spawn an agent").await?;
        let Some(engine_id) = self.action_engine(identity, &request).await else {
            let session = self.spawn_session(identity, request).await?;
            return Ok(SpawnedAgent::Session { session });
        };
        let SpawnSessionRequest {
            workstream_id,
            stage,
            prompt,
            model,
            effort,
            permission_mode,
            attached_docs,
            title,
            harness,
        } = request;
        let child = PtyChild {
            workstream_id: workstream_id.clone(),
            engine_id,
            stage: Some(stage.unwrap_or(Stage::General)),
            attached_docs: attached_docs.clone(),
            prompt: Some(prompt.clone()),
            permission_mode,
            model: model.clone(),
            effort: effort.clone(),
            title: title.clone(),
            session_fallback: true,
        };
        if let Some(agent) = self.launch_pty_child(identity, child).await? {
            return Ok(SpawnedAgent::Pty { agent });
        }
        let session = self
            .spawn_session(
                identity,
                SpawnSessionRequest {
                    workstream_id,
                    stage,
                    prompt,
                    harness,
                    model,
                    effort,
                    permission_mode,
                    attached_docs,
                    title,
                },
            )
            .await?;
        Ok(SpawnedAgent::Session { session })
    }

    async fn action_engine(
        &self,
        identity: &AgentIdentity,
        request: &SpawnSessionRequest,
    ) -> Option<String> {
        let multiplexer = self.runtime.settings.get().await.multiplexer;
        let default_engine = multiplexer.action_engine()?;
        let engine_id = match request.harness {
            Some(harness) => {
                let id = crate::agent::support(harness).terminal.engine_id;
                if !multiplexer.engine_enabled(id) {
                    return None;
                }
                id.to_string()
            }
            None => default_engine,
        };
        if request.stage.is_some_and(|s| !carries_stage(&engine_id, s)) {
            return None;
        }
        let engine_harness = crate::agent::terminal_by_engine(&engine_id).map(|(h, _)| h);
        let target_harness = request.harness.or(identity.harness);
        if (request.model.is_some() || request.effort.is_some()) && engine_harness != target_harness
        {
            return None;
        }
        if engine_harness.is_none() && self.check_unhooked_input(identity, false).await.is_err() {
            return None;
        }
        Some(engine_id)
    }

    /// Launches a PTY agent for the caller; every attached desktop adopts it in a background tab.
    pub async fn spawn_pty_agent(
        &self,
        identity: &AgentIdentity,
        request: SpawnPtyAgentRequest,
    ) -> Result<PtyAgent> {
        self.check_not_protected(identity, "spawn a terminal agent")
            .await?;
        let SpawnPtyAgentRequest {
            workstream_id,
            engine_id,
            stage,
            attached_docs,
            prompt,
            bypass,
            permission_mode,
            model,
            effort,
            title,
        } = request;
        let permission_mode = if bypass {
            Some(PermissionMode::BypassPermissions)
        } else {
            permission_mode
        };
        self.launch_pty_child(
            identity,
            PtyChild {
                workstream_id,
                engine_id,
                // Docs ride in a stage's first prompt.
                stage: stage.or((!attached_docs.is_empty()).then_some(Stage::General)),
                attached_docs,
                prompt,
                permission_mode,
                model,
                effort,
                title,
                session_fallback: false,
            },
        )
        .await
        .map(|agent| agent.expect("only a session fallback yields no agent"))
    }

    /// `None` when the TUI came up unhooked for a caller that may not type into it, and the child falls back.
    async fn launch_pty_child(
        &self,
        identity: &AgentIdentity,
        child: PtyChild,
    ) -> Result<Option<PtyAgent>> {
        let PtyChild {
            workstream_id,
            engine_id,
            stage,
            attached_docs,
            prompt,
            permission_mode,
            model,
            effort,
            title,
            session_fallback,
        } = child;
        let configured = self.runtime.settings.get().await.multiplexer.engines;
        let model = self
            .child_model(model, engines::harness_of(&engine_id))
            .await;
        // An unknown id would launch as a bare command, a shell the agent could then type into.
        if !engines::is_known(&configured, &engine_id) {
            return Err(denied(&format!("{engine_id} is not a configured engine")));
        }
        if let Some(stage) = stage.filter(|s| !carries_stage(&engine_id, *s)) {
            return Err(denied(&format!(
                "{engine_id} cannot run the {} stage; only claude-code applies its tool lists",
                stage.as_str()
            )));
        }
        let prompted = stage.is_some() || prompt.as_ref().is_some_and(|p| !p.trim().is_empty());
        if prompted && !hookable(&engine_id) {
            self.check_unhooked_input(identity, false).await?;
        }
        // Asking for a mode makes the spawn check refuse one above the caller's.
        let check = self
            .check_spawn(
                identity,
                &workstream_id,
                stage.unwrap_or(Stage::General),
                None,
                permission_mode,
                &attached_docs,
            )
            .await?;
        let mode = check.permission_mode;
        self.hand_off_lead_worktree(&check.workstream).await?;
        let bypass = mode == PermissionMode::BypassPermissions;
        let label = self.caller_label(identity).await;
        let (stage_prompt, prompt) = match stage {
            Some(stage) => {
                let input = prompt.unwrap_or_default();
                (
                    Some(PtyFirstPrompt {
                        stage,
                        input,
                        attached_docs,
                    }),
                    None,
                )
            }
            None => (None, prompt),
        };
        let (cols, rows) = self
            .runtime
            .terminals
            .agent_fit()
            .unwrap_or((SPAWN_COLS, SPAWN_ROWS));
        let (_, launched) = self
            .runtime
            .terminals()
            .launch_agent(LaunchAgentRequest {
                workstream_id: check.workstream.id.clone(),
                engine_id: engine_id.clone(),
                session: PtyLaunchSession {
                    session_id: None,
                    resume: false,
                    bypass,
                    model,
                    // Even `default`: without the flag claude takes the user's own `defaultMode`,
                    // and a stage its policy's, either of which can outrank the caller.
                    permission_mode: Some(permission_mode_flag(mode).to_string()),
                    effort,
                    first_prompt: stage_prompt.clone(),
                    stage,
                },
                cols,
                rows,
                lineage: Some(PtyLineage {
                    parent: identity.caller.clone(),
                    depth: check.depth,
                    mode,
                }),
                resume_of: None,
            })
            .await?;
        // A claude, codex or antigravity that came up unhooked (old codex, a user `--settings`) gets the same rule.
        let mode_held = self
            .runtime
            .pty_agents
            .snapshot(&launched.terminal_id)
            .is_some_and(|s| s.mode_held);
        if prompted
            && (!launched.hooked || !mode_held)
            && let Err(e) = self.check_unhooked_input(identity, false).await
        {
            // WHY: a Restart of the new terminal holds its lock and waits for this spawner's slot.
            drop(check);
            let _ = self
                .runtime
                .terminals()
                .close(CloseTerminalRequest {
                    terminal_id: launched.terminal_id.clone(),
                })
                .await;
            return if session_fallback { Ok(None) } else { Err(e) };
        }
        let snapshot = self.runtime.pty_agents.snapshot(&launched.terminal_id);
        let mut agent = snapshot.as_ref().map_or_else(
            || PtyAgent {
                terminal_id: launched.terminal_id.clone(),
                workstream_id: check.workstream.id.clone(),
                engine_id,
                state: PtyAgentState::Exited,
                provider_session_id: launched.provider_session_id.clone(),
                activity: None,
                actions: None,
                last_reply: None,
                last_reply_stale: false,
                spawned_by: Some(identity.caller.clone()),
                hooked: launched.hooked,
                title: None,
                status: Default::default(),
                turn_started_at: None,
                tasks: None,
                stage,
            },
            |s| s.agent.clone(),
        );
        let _ = self.runtime.events.send(RuntimeEvent::UiRequested {
            request: UiRequest::OpenTerminalTab {
                workstream_id: agent.workstream_id.clone(),
                terminal_id: agent.terminal_id.clone(),
                engine_id: agent.engine_id.clone(),
                provider_session_id: agent.provider_session_id.clone(),
                bypass,
            },
        });
        // After the tab opens, so desktops adopt it as they do a generated title, which it then rules out.
        if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
            self.runtime
                .pty_agents
                .set_title(&agent.terminal_id, title.clone());
            agent.title = Some(title);
        }
        // After the hooked check, so a refused spawn activates no plan; the header trails a leading `/skill`.
        let text = if let Some(fp) = stage_prompt {
            let text = self
                .runtime
                .sessions()
                .pty_first_prompt(
                    &check.workstream,
                    engines::harness_of(&agent.engine_id),
                    fp,
                    Some(&identity.caller),
                )
                .await;
            Some(format!(
                "{text}\n\n{}\n\n{}",
                header(identity, &label),
                spawner_note(identity, &label)
            ))
        } else {
            prompt.filter(|p| !p.trim().is_empty()).map(|prompt| {
                format!(
                    "{}\n\n{}",
                    pipeline::headed(&header(identity, &label), &prompt),
                    spawner_note(identity, &label)
                )
            })
        };
        if let (Some(text), Some(snapshot)) = (text, snapshot) {
            // A wait right after the spawn must not see the pre-prompt idle as the agent's answer.
            let agents = self.runtime.pty_agents.clone();
            agents.owe_prompt(&agent.terminal_id, PROMPT_WAIT);
            let runtime = self.runtime.handle.clone();
            let (caller, project) = (identity.caller.clone(), identity.project_path.clone());
            // A worktree hyprlayer made is one the user already chose to work in.
            let trust = match check.workstream.app_owns_worktree() {
                true => trusted_folders(&check.workstream.worktree_path),
                false => Vec::new(),
            };
            tokio::spawn(async move {
                let Some(detail) = first_prompt(agents, snapshot, text, trust).await else {
                    return;
                };
                if let Some(rt) = runtime.upgrade() {
                    rt.agent_control().report_to(caller, project, detail);
                }
            });
        }
        Ok(Some(agent))
    }

    /// A headed paste into a PTY agent the caller spawned; hop-counted unless the caller is a Lead.
    pub async fn send_pty_message(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
        text: &str,
        interrupt: bool,
    ) -> Result<MessageDelivery> {
        self.require_full(identity).await?;
        self.check_can_hand_work_to_pty(identity, terminal_id)
            .await?;
        if let Some(row) = self.stored(terminal_id).await?
            && let Some(delivery) = self.resume_with(identity, &row, text).await?
        {
            return Ok(delivery);
        }
        let target = self.pty_target(identity, terminal_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        self.check_unhooked_input(identity, holds_mode(&target))
            .await?;
        let label = self.caller_label(identity).await;
        let headed = pipeline::headed(&header(identity, &label), text);
        let agents = &self.runtime.pty_agents;
        let _input = target.input.lock().await;
        // Read under the lock: a bar change or message that held it may have moved the agent on.
        if let Some(reason) = painted_refusal(agents, terminal_id).await {
            return Err(denied(reason));
        }
        if !identity.lead {
            self.admit_hop(
                &AgentCaller::Terminal {
                    terminal_id: terminal_id.to_string(),
                },
                &target.agent.workstream_id,
                &target.agent.engine_id,
            )
            .await?;
        }
        let busy = agents
            .snapshot(terminal_id)
            .is_some_and(|now| now.agent.state != PtyAgentState::Idle || now.prompt_owed);
        let interrupted = interrupt && busy;
        if interrupted {
            if !target.agent.hooked {
                return Err(denied(
                    "that agent's engine reports no state, so nothing would say when an interrupt ended its turn",
                ));
            }
            interrupt_turn(agents, terminal_id, &target.session).await?;
        }
        let delivery = if interrupted
            || agents.holds(terminal_id)
            || waits_for_idle(agents, terminal_id, &headed)
        {
            if agents.hold(terminal_id, headed) == Some(true) {
                tokio::spawn(deliver_held(
                    self.runtime.pty_agents.clone(),
                    terminal_id.to_string(),
                ));
            }
            match interrupted {
                true => MessageDelivery::Interrupted,
                false => MessageDelivery::Queued,
            }
        } else {
            // Before the write, so a fast `UserPromptSubmit` settles it rather than racing it.
            agents.owe_prompt(terminal_id, PROMPT_ACK);
            paste(agents, terminal_id, &target.session, &headed).await?;
            MessageDelivery::Sent
        };
        if !identity.lead {
            self.record_hop(terminal_id).await;
        }
        if let Err(e) = self
            .runtime
            .workstreams()
            .resume_building_from_message(
                &target.agent.workstream_id,
                target.agent.stage.unwrap_or(Stage::General),
                target
                    .agent
                    .spawned_by
                    .as_ref()
                    .and_then(AgentCaller::session_id),
                text,
            )
            .await
        {
            tracing::warn!(
                "workstream {}: stage not reverted: {e}",
                target.agent.workstream_id
            );
        }
        Ok(delivery)
    }

    /// An exited agent the caller spawned, resumed in place with the message as its first turn;
    /// `None` when something else resumed it first, so the message goes in as to any live one.
    async fn resume_with(
        &self,
        identity: &AgentIdentity,
        row: &PtyAgentRow,
        text: &str,
    ) -> Result<Option<MessageDelivery>> {
        let terminal_id = row.terminal_id.as_str();
        self.check_workstream(identity, &row.workstream_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        if !identity.lead {
            self.admit_hop(
                &AgentCaller::Terminal {
                    terminal_id: terminal_id.to_string(),
                },
                &row.workstream_id,
                &row.engine_id,
            )
            .await?;
        }
        let label = self.caller_label(identity).await;
        let headed = pipeline::headed(&header(identity, &label), text);
        match self
            .resume_pty(terminal_id, ResumeCause::Message(headed))
            .await?
        {
            Resumed::Launched => {
                if !identity.lead {
                    self.record_hop(terminal_id).await;
                }
                if let Err(e) = self
                    .runtime
                    .workstreams()
                    .resume_building_from_message(
                        &row.workstream_id,
                        row.launch.stage.unwrap_or(Stage::General),
                        row.spawned_by.as_ref().and_then(AgentCaller::session_id),
                        text,
                    )
                    .await
                {
                    tracing::warn!("workstream {}: stage not reverted: {e}", row.workstream_id);
                }
                Ok(Some(MessageDelivery::Sent))
            }
            Resumed::Live => Ok(None),
            Resumed::Skipped(_) => Err(denied("that agent cannot be resumed")),
        }
    }

    /// Ends a PTY agent the caller spawned, freeing its live-children slot; an exited one's row
    /// goes, so nothing resumes it.
    pub async fn kill_pty_agent(&self, identity: &AgentIdentity, terminal_id: &str) -> Result<()> {
        self.require_full(identity).await?;
        match self.stored(terminal_id).await? {
            Some(row) => self.check_workstream(identity, &row.workstream_id).await?,
            None => {
                self.pty_target(identity, terminal_id).await?;
            }
        }
        self.check_descendant(identity, terminal_id, false).await?;
        self.halting(terminal_id, &identity.caller).await;
        self.runtime
            .terminals()
            .close(CloseTerminalRequest {
                terminal_id: terminal_id.to_string(),
            })
            .await
    }

    /// Renames a running PTY agent the caller spawned. An exited one is refused: its tab is gone.
    pub async fn set_pty_agent_title(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
        title: &str,
    ) -> Result<()> {
        self.require_full(identity).await?;
        self.pty_target(identity, terminal_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        let title = title.trim();
        if title.is_empty() {
            return Err(denied("a title cannot be blank"));
        }
        self.runtime
            .pty_agents
            .set_title(terminal_id, title.to_string());
        Ok(())
    }

    /// Esc, the TUI's interrupt, into a PTY agent the caller spawned; never a human turn.
    pub async fn interrupt_pty_agent(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
    ) -> Result<()> {
        self.require_full(identity).await?;
        let target = self.pty_target(identity, terminal_id).await?;
        self.check_descendant(identity, terminal_id, false).await?;
        self.halting(terminal_id, &identity.caller).await;
        interrupt_turn(&self.runtime.pty_agents, terminal_id, &target.session).await
    }

    pub async fn read_terminal(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
        lines: u32,
    ) -> Result<String> {
        let target = self.pty_target(identity, terminal_id).await?;
        let lines = lines.clamp(1, READ_LINES_CAP) as usize;
        let cols = target.session.size().1.into();
        Ok(target
            .session
            .screen()
            .text_tail(lines)
            .unwrap_or_else(|| text::tail(&target.session.scrollback_bytes(), cols, lines)))
    }

    /// `wait_session` over a hooked PTY agent's folded state.
    pub async fn wait_pty_agent(
        &self,
        identity: &AgentIdentity,
        terminal_id: &str,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<WaitOutcome> {
        if self.runtime.pty_agents.snapshot(terminal_id).is_none()
            && let Some(row) = self.stored(terminal_id).await?
        {
            self.check_workstream(identity, &row.workstream_id).await?;
            let last_reply = self.whole_last_reply(&row).await;
            let last_reply_stale = last_reply.is_some() && (row.last_reply_stale || row.working);
            return Ok(WaitOutcome {
                state: Observed::Exited.as_str().to_string(),
                last_reply,
                last_reply_stale,
                stalled: false,
                timed_out: false,
            });
        }
        let first = self.pty_target(identity, terminal_id).await?;
        if !first.agent.hooked {
            return Err(denied(
                "that agent's engine reports no state to wait on; read its terminal instead",
            ));
        }
        let awaiting = self
            .runtime
            .child_notices
            .awaiting(terminal_id, identity.caller.id());
        let waited = self.wait_pty_until(first, until, timeout_ms).await;
        handed_over(awaiting, waited)
    }

    async fn wait_pty_until(
        &self,
        first: PtySnapshot,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<(WaitOutcome, ChildTurn)> {
        let terminal_id = first.agent.terminal_id.clone();
        let terminal_id = terminal_id.as_str();
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.into()).min(WAIT_CAP);
        let (mut signals, mut last_reply, mut last_reply_stale) =
            (first.signals, first.reply, first.agent.last_reply_stale);
        let mut turn = first.turn;
        let mut moved = Instant::now();
        loop {
            let observed = match self.runtime.pty_agents.snapshot(terminal_id) {
                Some(now) => {
                    turn = now.turn;
                    if now.signals != signals {
                        signals = now.signals;
                        moved = Instant::now();
                    }
                    last_reply = now.reply;
                    last_reply_stale = now.agent.last_reply_stale;
                    if now.prompt_owed && !asking(now.agent.state) {
                        Observed::Working
                    } else {
                        observe_pty(now.agent.state)
                    }
                }
                None => Observed::Exited,
            };
            let outcome = |stalled, timed_out| {
                let outcome = WaitOutcome {
                    state: observed.as_str().to_string(),
                    last_reply: last_reply.clone(),
                    last_reply_stale,
                    stalled,
                    timed_out,
                };
                (outcome, ChildTurn::Count(turn))
            };
            if observed.reaches(until) {
                return Ok(outcome(false, false));
            }
            if observed != Observed::Working && moved.elapsed() >= STALL {
                return Ok(outcome(true, false));
            }
            if Instant::now() >= deadline {
                return Ok(outcome(false, true));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// A goal on the caller or a session it spawned, or on a new session under `spawn_session`'s limits.
    pub async fn start_goal(
        &self,
        identity: &AgentIdentity,
        request: StartGoalRequest,
    ) -> Result<Goal> {
        self.require_full(identity).await?;
        self.check_not_protected(identity, "start a goal").await?;
        let StartGoalRequest { target, spec } = request;
        let label = self.caller_label(identity).await;
        let author = Some(author(identity, label));
        let goals = self.runtime.goals();
        match target {
            GoalTarget::Session { session_id } => {
                self.check_session(identity, &session_id).await?;
                self.check_descendant(identity, &session_id, true).await?;
                let sessions = self.runtime.sessions();
                let row = sessions.get(&session_id).await?;
                let _slot = match &row {
                    Some(row) if !sessions.is_live(&session_id).await => {
                        self.refuse_person_stopped(&session_id).await?;
                        self.admit_revive(Some(&identity.caller), row).await?
                    }
                    _ => None,
                };
                let spec = match row {
                    Some(row) => goals.fill_omitted_limits(spec, row.harness).await,
                    None => spec,
                };
                let target = GoalTarget::Session { session_id };
                goals.start(StartGoalRequest { target, spec }, author).await
            }
            GoalTarget::NewSession {
                workstream_id,
                stage,
                harness,
                model,
                effort,
                permission_mode,
                attached_docs,
            } => {
                let check = self
                    .check_spawn(
                        identity,
                        &workstream_id,
                        stage,
                        harness,
                        permission_mode,
                        &attached_docs,
                    )
                    .await?;
                let model = self
                    .child_model(model, Some(check.harness.unwrap_or_default()))
                    .await;
                let spec = goals
                    .fill_omitted_limits(spec, check.harness.unwrap_or_default())
                    .await;
                let target = GoalTarget::NewSession {
                    workstream_id,
                    stage,
                    harness: check.harness,
                    model,
                    effort,
                    // Never `None`: a stage's own default can outrank the caller.
                    permission_mode: Some(check.permission_mode),
                    attached_docs,
                };
                goals
                    .start_with(StartGoalRequest { target, spec }, author, check.lineage)
                    .await
            }
        }
    }

    pub(super) async fn observe(&self, session_id: &str, asking: bool) -> Observed {
        if !self.runtime.sessions().is_live(session_id).await {
            Observed::Exited
        } else if asking {
            Observed::NeedsYou
        } else if is_idle(&self.runtime.session_actors, session_id).await
            && !self.runtime.child_notices.owes_followup(session_id)
        {
            Observed::Idle
        } else {
            Observed::Working
        }
    }

    async fn outcome(
        &self,
        session_id: &str,
        observed: Observed,
        stalled: bool,
        timed_out: bool,
    ) -> Result<WaitOutcome> {
        Ok(WaitOutcome {
            state: observed.as_str().to_string(),
            last_reply: self.last_turn(session_id).await?.reply,
            last_reply_stale: false,
            stalled,
            timed_out,
        })
    }

    /// Only the latest turn's rows: its open ask and its last top-level reply.
    pub(super) async fn last_turn(&self, session_id: &str) -> Result<LastTurn> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let tail = blocking(move || {
            let turns = db.count_user_messages(&id)?;
            let from = db.nth_user_message_seq(&id, turns)?;
            db.session_log_after(&id, from.map(|seq| seq - 1))
        })
        .await?;
        let mut last = LastTurn {
            asking: false,
            reply: None,
        };
        for entry in tail {
            last.asking = asks_after(last.asking, &entry.event);
            if let SessionEvent::AssistantText {
                text,
                parent_id: None,
                ..
            } = entry.event
            {
                last.reply = Some(text);
            }
        }
        Ok(last)
    }

    /// An unhooked PTY reports no prompt, so typed input could answer one; only a bypass caller may risk it.
    pub(super) async fn check_unhooked_input(
        &self,
        identity: &AgentIdentity,
        hooked: bool,
    ) -> Result<()> {
        if hooked || self.mode_of(identity).await == Some(PermissionMode::BypassPermissions) {
            return Ok(());
        }
        Err(denied(
            "that agent reports no state, so typed input could answer a prompt it shows",
        ))
    }

    /// How a message names its sender: its title, or a terminal's engine when it has none.
    pub(super) async fn caller_label(&self, identity: &AgentIdentity) -> String {
        if identity.lead {
            return super::leads::LEAD_TITLE.to_string();
        }
        match &identity.caller {
            AgentCaller::Session { session_id } => {
                match self.runtime.sessions().get(session_id).await {
                    Ok(Some(session)) => session_label(&session),
                    _ => "an agent".to_string(),
                }
            }
            AgentCaller::Terminal { terminal_id } => self
                .runtime
                .pty_agents
                .list(Some(&identity.workstream_id))
                .into_iter()
                .find(|a| &a.terminal_id == terminal_id)
                .map_or_else(
                    || "a terminal agent".to_string(),
                    |a| a.title.unwrap_or(a.engine_id),
                ),
        }
    }
}

fn header(identity: &AgentIdentity, label: &str) -> String {
    format!("[from agent \"{label}\" · {}]", identity.caller.id())
}

/// How the note after a spawned agent's prompt begins. It is for the agent: a desktop hides it.
pub const SPAWNER_NOTE: &str = "Your spawner is ";

/// Claude's own `SendMessage` reaches only the sessions its CLI tracks, never a hyprlayer agent.
fn spawner_note(identity: &AgentIdentity, label: &str) -> String {
    let id = identity.caller.id();
    match identity.caller {
        AgentCaller::Session { .. } => format!(
            "{SPAWNER_NOTE}{label} (session {id}). Your final reply is your report. To message it \
             mid-task, use mcp__hyprlayer__message_agent with session_id {id}, not SendMessage. \
             hyprlayer refuses the message if that session runs in a higher permission mode than \
             yours."
        ),
        AgentCaller::Terminal { .. } => format!(
            "{SPAWNER_NOTE}{label} (terminal {id}). Your final reply is your report. The agents a \
             terminal agent spawns can't message it, and SendMessage can't reach it."
        ),
    }
}

/// The `agent:` prefix is how desktops tell an agent's turn from a person's.
pub(super) fn author(identity: &AgentIdentity, label: String) -> ClientRef {
    ClientRef {
        client_id: format!("{}{}", ClientRef::AGENT_PREFIX, identity.caller.id()),
        device: label,
    }
}

pub(crate) const LEAD_NAME: &str = "Lead";

pub(crate) fn agent_label(session: &Session) -> String {
    match session.lead {
        true => LEAD_NAME.to_string(),
        false => session_label(session),
    }
}

pub(crate) fn session_label(session: &Session) -> String {
    session
        .title
        .clone()
        .unwrap_or_else(|| format!("{} session", session.stage.as_str()))
}

/// `exited` while still registered is a session ending inside a live process, as `/clear` does.
pub(super) fn observe_pty(state: PtyAgentState) -> Observed {
    match state {
        PtyAgentState::Idle => Observed::Idle,
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => Observed::NeedsYou,
        PtyAgentState::Starting | PtyAgentState::Working | PtyAgentState::Exited => {
            Observed::Working
        }
    }
}

fn paste_check(agents: &PtyAgents, terminal_id: &str) -> Paste {
    let Some(now) = agents.snapshot(terminal_id) else {
        return Paste::Refused("that agent is no longer running");
    };
    if asking(now.agent.state) {
        return Paste::Refused(
            "that agent is asking its user something, and a message now would answer it; \
             read_prompt shows the prompt and answer_prompt answers it",
        );
    }
    if is_antigravity(&now.agent) {
        return match now.session.screen().rows() {
            Some(rows) => antigravity::paste_check(&rows),
            None => Paste::Refused("the agent's screen can't be read"),
        };
    }
    now.screen
        .as_deref()
        .map_or(Paste::Lands, pty_controls::paste_check)
}

fn refusal(check: Paste) -> Option<&'static str> {
    match check {
        Paste::Lands => None,
        Paste::Refused(reason) => Some(reason),
        Paste::Unpainted => Some(
            "the agent's screen shows neither its input box nor a prompt; look with read_terminal",
        ),
    }
}

pub(super) fn paste_refusal(agents: &PtyAgents, terminal_id: &str) -> Option<&'static str> {
    refusal(paste_check(agents, terminal_id))
}

async fn painted_refusal(agents: &PtyAgents, terminal_id: &str) -> Option<&'static str> {
    let deadline = Instant::now() + SCREEN_WAIT;
    loop {
        match paste_check(agents, terminal_id) {
            Paste::Unpainted if Instant::now() < deadline => tokio::time::sleep(REPAINT_POLL).await,
            check => return refusal(check),
        }
    }
}

fn is_antigravity(agent: &PtyAgent) -> bool {
    agent.engine_id == ANTIGRAVITY_ENGINE
}

/// Hooked, and launched under the permission mode asked for (hooked claude/codex, or Antigravity
/// with injected `--settings`).
pub(super) fn holds_mode(snapshot: &PtySnapshot) -> bool {
    snapshot.agent.hooked && snapshot.mode_held
}

/// claude takes in a slash command sent mid-turn as a queued prompt, and can run it as plain text.
/// What Antigravity does with anything typed mid-turn is unproven, so it all waits.
fn waits_for_idle(agents: &PtyAgents, terminal_id: &str, text: &str) -> bool {
    agents.snapshot(terminal_id).is_some_and(|now| {
        let should_wait =
            crate::agent::terminal_by_engine(&now.agent.engine_id).is_some_and(|(_, terminal)| {
                match terminal.mid_turn_wait {
                    crate::agent::MidTurnWait::Never => false,
                    crate::agent::MidTurnWait::LeadingCommand => {
                        pipeline::leading_command(text).is_some()
                    }
                    crate::agent::MidTurnWait::Always => true,
                }
            });
        should_wait && (now.agent.state != PtyAgentState::Idle || now.prompt_owed)
    })
}

/// Types the held messages one per idle, in order, as `send_pty_message` would have.
async fn deliver_held(agents: Arc<PtyAgents>, terminal_id: String) {
    let ready = || {
        agents
            .snapshot(&terminal_id)
            .is_some_and(|now| now.agent.state == PtyAgentState::Idle && !now.prompt_owed)
            && paste_refusal(&agents, &terminal_id).is_none()
    };
    loop {
        let Some(now) = agents.snapshot(&terminal_id) else {
            return;
        };
        if ready() {
            let _input = now.input.lock().await;
            if ready() {
                let Some(text) = agents.next_held(&terminal_id) else {
                    return;
                };
                agents.owe_prompt(&terminal_id, PROMPT_ACK);
                if let Err(e) = paste(&agents, &terminal_id, &now.session, &text).await {
                    tracing::warn!("terminal {terminal_id}: a held message was not delivered: {e}");
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// In vim mode (claude or Antigravity) the first Esc only leaves INSERT, so a second stops the turn.
async fn interrupt_turn(
    agents: &Arc<PtyAgents>,
    terminal_id: &str,
    pty: &PtySession,
) -> Result<()> {
    let inserting = agents
        .snapshot(terminal_id)
        .and_then(|now| {
            let screen = now
                .screen
                .or_else(|| is_antigravity(&now.agent).then(|| now.session.screen()))?;
            screen.rows()
        })
        .is_some_and(|rows| {
            rows.iter()
                .rev()
                .filter(|r| !r.trim().is_empty())
                .take(4)
                .any(|r| r.contains("-- INSERT --"))
        });
    pty.write_input(b"\x1b")?;
    if inserting {
        tokio::time::sleep(ESC_GAP).await;
        pty.write_input(b"\x1b")?;
    }
    // A cancelled ask fires no hook, so only the screen can say the agent is idle again.
    agents.note_input(terminal_id);
    Ok(())
}

/// Bracketed paste, then Enter on its own: a CR inside the paste is a newline to the TUI. Call it
/// under the input lock once `paste_refusal` passes.
pub(super) async fn paste(
    agents: &PtyAgents,
    terminal_id: &str,
    pty: &PtySession,
    text: &str,
) -> Result<()> {
    // An ESC in the text could end the paste early and type the rest as keys.
    let text = text.replace('\x1b', "");
    let type_leading = agents
        .snapshot(terminal_id)
        .and_then(|now| crate::agent::terminal_by_engine(&now.agent.engine_id))
        .is_some_and(|(_, terminal)| terminal.type_leading_command);
    let mut text = text.as_str();
    if let Some((command, rest)) = pipeline::leading_command(text).filter(|_| type_leading) {
        // claude reads a slash command inside a bracketed paste as plain text, so the command line
        // is typed; the rest pasted after it on the same input becomes the command's arguments.
        pty.write_input(command.as_bytes())?;
        tokio::time::sleep(PASTE_SETTLE).await;
        if rest.trim().is_empty() {
            return submit(agents, terminal_id, pty).await;
        }
        pty.write_input(b" ")?;
        text = rest;
    }
    pty.write_input(format!("\x1b[200~{text}\x1b[201~").as_bytes())?;
    tokio::time::sleep(PASTE_SETTLE).await;
    submit(agents, terminal_id, pty).await
}

enum SubmitCheck {
    Ready,
    Repainting,
    Prompted,
    Exited(Option<i32>),
}

fn exited_detail(code: Option<i32>, pty: &PtySession) -> String {
    let tail: Vec<String> = pty
        .screen()
        .rows()
        .unwrap_or_default()
        .into_iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    let tail = if !tail.is_empty() {
        let start = tail.len().saturating_sub(6);
        tail[start..].join("\n")
    } else {
        let bytes = pty.tail_bytes(2048);
        let raw = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let start = lines.len().saturating_sub(6);
        lines[start..].join("\n")
    };
    let head = match code {
        Some(code) => format!("the agent exited (code {code}) before the message could be sent"),
        None => "the agent exited before the message could be sent".to_string(),
    };
    if tail.is_empty() {
        head
    } else {
        format!("{head}:\n{tail}")
    }
}

async fn submit(agents: &PtyAgents, terminal_id: &str, pty: &PtySession) -> Result<()> {
    let deadline = Instant::now() + SCREEN_WAIT;
    let check = loop {
        match submittable(agents, terminal_id, pty) {
            SubmitCheck::Repainting if Instant::now() < deadline => {
                tokio::time::sleep(REPAINT_POLL).await;
            }
            shown => break shown,
        }
    };
    match check {
        SubmitCheck::Ready => {
            pty.write_input(b"\r")?;
            Ok(())
        }
        SubmitCheck::Exited(code) => {
            agents.clear_prompt_owed(terminal_id);
            Err(denied(&exited_detail(code, pty)))
        }
        SubmitCheck::Prompted | SubmitCheck::Repainting => {
            agents.clear_prompt_owed(terminal_id);
            if let Some(code) = pty.exited() {
                return Err(denied(&exited_detail(code, pty)));
            }
            Err(denied(
                "a prompt opened while the message was pasted, so it was left unsent in the agent's input",
            ))
        }
    }
}

// WHY: mid-repaint the screen shows neither the box nor a prompt, so `Repainting` waits for the next read.
fn submittable(agents: &PtyAgents, terminal_id: &str, pty: &PtySession) -> SubmitCheck {
    if let Some(code) = pty.exited() {
        return SubmitCheck::Exited(code);
    }
    let Some(now) = agents.snapshot(terminal_id) else {
        return SubmitCheck::Exited(pty.exited().flatten());
    };
    if asking(now.agent.state) {
        return SubmitCheck::Prompted;
    }
    if is_antigravity(&now.agent) {
        let Some(rows) = pty.screen().rows() else {
            return SubmitCheck::Repainting;
        };
        return match antigravity::classify(&rows) {
            Some(_) if antigravity::composing(&rows) => SubmitCheck::Ready,
            Some(_) => SubmitCheck::Prompted,
            None => SubmitCheck::Repainting,
        };
    }
    let Some(screen) = now.screen else {
        return SubmitCheck::Ready;
    };
    let Some(rows) = screen.rows() else {
        return SubmitCheck::Repainting;
    };
    match (composing(&rows), covered(&rows)) {
        (true, _) => SubmitCheck::Ready,
        (false, true) => SubmitCheck::Prompted,
        (false, false) => SubmitCheck::Repainting,
    }
}

/// Types an app action's prompt into a just-launched PTY agent once its TUI is ready.
pub(crate) fn send_first_prompt(agents: Arc<PtyAgents>, terminal_id: &str, text: String) {
    let Some(snapshot) = agents.snapshot(terminal_id) else {
        tracing::warn!("terminal {terminal_id}: gone before its first prompt");
        return;
    };
    agents.owe_prompt(terminal_id, PROMPT_WAIT);
    tokio::spawn(async move {
        let _ = first_prompt(agents, snapshot, text, Vec::new()).await;
    });
}

/// A worktree's path as given and as resolved: an engine may name either in its trust prompt.
fn trusted_folders(worktree: &str) -> Vec<String> {
    let resolved = std::fs::canonicalize(worktree)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| p != worktree);
    std::iter::once(worktree.to_string())
        .chain(resolved)
        .collect()
}

fn startup_prompt_blocked(rows: &[String], check_trust: bool) -> bool {
    (check_trust && pty_controls::folder_trust(rows).is_some()) || pty_controls::codex_dialog(rows)
}

fn report_first_prompt_outcome(
    terminal_id: &str,
    sent: Option<Result<()>>,
    launch: &PtySnapshot,
    agents: &PtyAgents,
) -> Option<String> {
    match sent {
        Some(Ok(())) => None,
        Some(Err(e)) => {
            tracing::warn!("terminal {terminal_id}: its first prompt was not written: {e}");
            let gone = launch.session.exited().is_some() || agents.snapshot(terminal_id).is_none();
            gone.then(|| {
                let detail = exited_detail(launch.session.exited().flatten(), &launch.session);
                format!("terminal {terminal_id}: {detail}")
            })
        }
        None => {
            let detail = exited_detail(launch.session.exited().flatten(), &launch.session);
            tracing::warn!(
                "terminal {terminal_id}: exited before its first prompt was sent: {detail}"
            );
            Some(format!("terminal {terminal_id}: {detail}"))
        }
    }
}

/// Waits for the TUI to be ready, however long a startup prompt holds it, then pastes under the
/// input lock: hooked, idle with nothing over its input box; unhooked, a quiet spell. A
/// folder-trust prompt naming one of `trust`, the launch's own worktree, gets one "Yes"; any other
/// holds the prompt until the person answers it. `false` when the agent exited first.
async fn first_prompt(
    agents: Arc<PtyAgents>,
    launch: PtySnapshot,
    text: String,
    trust: Vec<String>,
) -> Option<String> {
    let terminal_id = launch.agent.terminal_id.clone();
    let screen = launch.session.screen();
    let send = async || {
        agents.owe_prompt(&terminal_id, PROMPT_ACK);
        paste(&agents, &terminal_id, &launch.session, &text).await
    };
    // A prompt that comes back after an answer is answered again, up to `TRUST_TRIES`.
    let mut answers = 0;
    let mut answer_trust = |rows: &[String]| {
        let prompt = pty_controls::folder_trust(rows)?;
        let ours = prompt.names(&trust) && answers < TRUST_TRIES;
        answers += u32::from(ours);
        Some(ours)
    };
    let accept = async || {
        let _input = launch.input.lock().await;
        match pty_controls::accept_folder_trust(&screen, &launch.session).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                "terminal {terminal_id}: its folder-trust prompt never highlighted yes"
            ),
            Err(e) => {
                tracing::warn!(
                    "terminal {terminal_id}: its folder-trust prompt wasn't answered: {e}"
                )
            }
        }
    };
    let sent = if launch.agent.hooked {
        // `SessionStart` can idle it before claude has painted its input box.
        let idle = || {
            agents
                .snapshot(&terminal_id)
                .is_some_and(|now| now.agent.state == PtyAgentState::Idle)
                && paste_refusal(&agents, &terminal_id).is_none()
        };
        let starting = || {
            agents
                .snapshot(&terminal_id)
                .is_some_and(|now| now.agent.state == PtyAgentState::Starting)
        };
        let terminal = crate::agent::terminal_by_engine(&launch.agent.engine_id).map(|(_, t)| t);
        let starting_ready = terminal.is_some_and(|t| t.starting_quiet_spell_ready);
        let mut painted = !terminal.is_some_and(|t| t.idle_needs_quiet_spell);
        let mut reader = launch.session.subscribe();
        loop {
            if agents.snapshot(&terminal_id).is_none() {
                break None;
            }
            agents.owe_prompt(&terminal_id, PROMPT_WAIT);
            let rows = screen.rows();
            match rows.as_deref().and_then(&mut answer_trust) {
                Some(true) => {
                    accept().await;
                    continue;
                }
                Some(false) => {
                    agents.startup_prompt(&terminal_id, true);
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                None => {}
            }
            if idle() && !painted {
                if !quiet_spell(&mut reader).await {
                    break None;
                }
                painted = true;
                continue;
            }
            if idle() {
                let _input = launch.input.lock().await;
                // Again under the lock: a bar change that held it may have opened a picker.
                if idle() {
                    break Some(send().await);
                }
            }
            // codex fires no hook until its first turn, so a quiet screen is its composer, up.
            if starting_ready && starting() {
                if !quiet_spell(&mut reader).await {
                    break None;
                }
                let _input = launch.input.lock().await;
                let blocked = screen
                    .rows()
                    .is_some_and(|rows| startup_prompt_blocked(&rows, true));
                if starting() && !blocked {
                    break Some(send().await);
                }
                continue;
            }
            let prompting = rows.is_some_and(|rows| match starting_ready {
                true => startup_prompt_blocked(&rows, false),
                false => pty_controls::covered(&rows),
            });
            agents.startup_prompt(&terminal_id, prompting);
            tokio::time::sleep(POLL).await;
        }
    } else {
        let mut reader = launch.session.subscribe();
        loop {
            if !quiet_spell(&mut reader).await {
                break None;
            }
            let Some(rows) = screen.rows() else {
                continue;
            };
            match answer_trust(&rows) {
                Some(true) => accept().await,
                Some(false) => {}
                None => {
                    let _input = launch.input.lock().await;
                    break Some(send().await);
                }
            }
        }
    };
    report_first_prompt_outcome(&terminal_id, sent, &launch, &agents)
}

fn handed_over(
    awaiting: Awaiting,
    waited: Result<(WaitOutcome, ChildTurn)>,
) -> Result<WaitOutcome> {
    waited.map(|(outcome, turn)| {
        awaiting.returned((outcome.state == Observed::Idle.as_str()).then_some(turn));
        outcome
    })
}

pub(super) async fn quiet_spell(reader: &mut RingReader) -> bool {
    loop {
        match tokio::time::timeout(PROMPT_QUIET, reader.skip()).await {
            Err(_) => return true,
            Ok(false) => return false,
            Ok(true) => {}
        }
    }
}

fn asks_after(asking: bool, event: &SessionEvent) -> bool {
    match event {
        SessionEvent::PermissionAsk { .. } | SessionEvent::QuestionAsk { .. } => true,
        SessionEvent::UserMessage { .. }
        | SessionEvent::AssistantText { .. }
        | SessionEvent::PermissionResolved { .. }
        | SessionEvent::QuestionAnswered { .. }
        | SessionEvent::ToolResult { .. }
        | SessionEvent::TurnDone { .. }
        | SessionEvent::Exited { .. } => false,
        _ => asking,
    }
}

pub(crate) fn lower(a: PermissionMode, b: PermissionMode) -> PermissionMode {
    if rank(b) < rank(a) { b } else { a }
}

/// Plan < DontAsk < Default < AcceptEdits < Auto < Bypass: a child never runs above its parent.
fn rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan => 0,
        PermissionMode::DontAsk => 1,
        PermissionMode::Default => 2,
        PermissionMode::AcceptEdits => 3,
        PermissionMode::Auto => 4,
        PermissionMode::BypassPermissions => 5,
    }
}

fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Plan => "plan",
        PermissionMode::Default => "default",
        PermissionMode::AcceptEdits => "accept-edits",
        PermissionMode::Auto => "auto",
        PermissionMode::DontAsk => "dont-ask",
        PermissionMode::BypassPermissions => "bypass",
    }
}
