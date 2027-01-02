use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use hyprlayer_models::goal::GoalEndReason;
use hyprlayer_models::session::{CommandCause, QuestionAnswers};
use hyprlayer_models::{
    AgentCaller, ContextBreakdown, PermissionModeOrigin, RelaunchReason, SessionContext,
    SessionGlance, SessionOrigin,
};
use tokio::sync::{broadcast, mpsc, watch};

use crate::AgentControlEndpoint;
use crate::agent::{self, AgentDriver, Harness, LiveRewind, Message, OwedCut};
use crate::agent_protections::{
    check_claude_sandbox_settings, check_provider_protections_for_mode, resolve_confined_paths,
};
use crate::antigravity::{
    AgyDriver, AgyGuardPolicy, AgyLeadGuardConfig, AgyPosture, Debt, LeadAskEvaluator,
    SpawnConfig as AgySpawnConfig, guard as agy_guard, stop_note::debt_after,
};
use crate::capability::{LaunchPolicy, launch_policy};
use crate::chat_agent::{
    ChatAgentResolveInput, ChatAgentSnapshot, agent_exists_in_list, is_linked_git_worktree,
    needed_git_vars_for_chat_agent, normalize_effort, resolve_chat_agent,
};
use crate::claude::driver::{self as claude_driver, Leftover};
use crate::claude::history::{self, Aside, Start};
use crate::claude::{
    ClaudeDriver, ExitOutcome, PermissionMode, SessionEvent, SessionState, SpawnConfig, memory,
};
use crate::codex::{
    self, AgentSandbox, CodexDriver, CollabMode, LeadSandbox, PriorTurns,
    SpawnConfig as CodexSpawnConfig, config_sets_developer_instructions,
};
use crate::error::{CoreError, Result};
use crate::lead;
use crate::opencode::runtime::{OpenCodeDriver, OpenCodeSessionOpts};
use crate::opencode::support::opencode_model_is_supported;
use crate::pipeline::{self, Stage};
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::process::{Identity, orphan};
use crate::review::sidecar;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::lead_post::ClearedLetter;
use crate::runtime::agent_control::lead_sandbox::SANDBOX_CARGO_ENV;
use crate::runtime::agent_control::leads::SeatClaim;
use crate::runtime::agent_control::spawn::{lower, session_label};
use crate::runtime::agent_control::{AgentIdentity, TokenGuard, inject, notices};
use crate::runtime::doc_status;
use crate::runtime::lead_dirs;
use crate::runtime::reap_orphans;
use crate::skills;
use crate::store::{
    AskedRewind, FirstTurnRecord, HeldMessage, LeadHandoff, LogCursor, NewSession, Rewinds,
    Session, SessionLogEntry, SessionStart, Workstream,
};
use hyprlayer_models::{ClientRef, CutBy, RewindReach, RuntimeEvent, SessionRev, SessionTurns};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SessionAttachment;
use super::followup::{self, Followup, FollowupTurn};
use super::forwarder::{Answers, Halt, Ingress};
use super::goal_loop::is_idle;
use super::lead_codex_home::{CodexLeadAuth, LeadCodexHome, auth_mtime, record_last_launch};
use super::recap;
use super::registry::{LeadLaunch, LiveState, MarkStopping, ResumeWaitGuard, StopWatch};
use super::wake::{open_background_tasks, stop_stands, stopped_mid_turn};
use super::workflow_bridge::{self, WorkflowChannel};

const EXIT_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitWait {
    Exited,
    Stopped,
    TimedOut,
}

async fn await_exit_or_stop(
    exited: &mut watch::Receiver<bool>,
    timeout: Duration,
    stop: Option<&mut StopWatch>,
) -> ExitWait {
    let gone = async {
        let _ = exited.wait_for(|done| *done).await;
    };
    match stop {
        Some(watch) => {
            tokio::select! {
                biased;
                () = watch.stopped() => ExitWait::Stopped,
                () = gone => ExitWait::Exited,
                () = tokio::time::sleep(timeout) => ExitWait::TimedOut,
            }
        }
        None => {
            tokio::select! {
                biased;
                () = gone => ExitWait::Exited,
                () = tokio::time::sleep(timeout) => ExitWait::TimedOut,
            }
        }
    }
}

/// How often a cap lift looks again at a session that was mid-turn.
const LIFT_RETRY: Duration = Duration::from_millis(500);

pub struct SessionService<'a> {
    pub(super) runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn sessions(&self) -> SessionService<'_> {
        SessionService { runtime: self }
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(join_err) => Err(CoreError::Io(std::io::Error::other(join_err.to_string()))),
    }
}

pub struct StartStageSessionRequest {
    pub workstream: Workstream,
    pub stage: Stage,
    pub input: String,
    pub attached_docs: Vec<String>,
    pub harness: Option<Harness>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub prompt_name: Option<String>,
    pub client_message_id: Option<String>,
    /// A person's link to the session this one follows from, such as a validation's implement session.
    pub parent_session_id: Option<String>,
    pub agent_key: Option<String>,
    pub allow_network: bool,
}

/// Who started a session, as its row records it.
pub struct SessionLineage {
    pub origin: SessionOrigin,
    pub parent_session_id: Option<String>,
    /// A spawning terminal and the child's depth; no row can name a terminal, so it is kept in memory.
    pub parent_terminal: Option<(String, u32)>,
    pub lead: bool,
    /// For a Lead: the Lead it takes over from, in the same write as its row.
    pub takes_over: Option<String>,
}

impl SessionLineage {
    pub fn user() -> Self {
        Self {
            origin: SessionOrigin::User,
            parent_session_id: None,
            parent_terminal: None,
            lead: false,
            takes_over: None,
        }
    }

    pub fn goal() -> Self {
        Self {
            origin: SessionOrigin::Goal,
            ..Self::user()
        }
    }

    pub fn lead(takes_over: Option<String>) -> Self {
        Self {
            lead: true,
            takes_over,
            ..Self::user()
        }
    }
}

pub struct StartedStageSession {
    pub session: Session,
    /// What a Lead took over, written with its row.
    pub handoff: Option<LeadHandoff>,
    pub prompt: String,
    pub launch: LaunchAndConverseParams,
}

pub struct LaunchAndConverseParams {
    session: Session,
    project_path: String,
    wire_prompt: String,
    stage: Stage,
    prompt_name: Option<String>,
    /// The client's id, or one minted for it: the first send, its failure record and a replay share it.
    client_message_id: String,
    attachments: Vec<String>,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<PermissionMode>,
    bodies: pipeline::ActionPromptBodies,
    extra_allowed_tools: Vec<String>,
    extra_disallowed_tools: Vec<String>,
    report_only: bool,
}

impl LaunchAndConverseParams {
    /// Claude allow rules on top of the stage's; other harnesses ignore them.
    pub(crate) fn allow_also(&mut self, rules: Vec<String>) {
        self.extra_allowed_tools.extend(rules);
    }

    /// Claude may not edit files or sync thoughts; other harnesses ignore it.
    pub(crate) fn report_only(&mut self) {
        self.extra_disallowed_tools.extend(
            pipeline::REPORT_ONLY_DENY
                .iter()
                .map(|rule| rule.to_string()),
        );
        self.report_only = true;
    }

    /// Who is asking, ahead of the first turn, and how to reach them, after it.
    pub(crate) fn frame_prompt(&mut self, header: &str, trailer: &str) {
        let body = pipeline::without_appended(&self.wire_prompt, &self.attachments)
            .unwrap_or_else(|| self.wire_prompt.clone());
        self.wire_prompt = pipeline::append_docs(
            format!("{}\n\n{trailer}", pipeline::headed(header, &body)),
            &self.attachments,
        );
    }

    fn into_parts(self) -> (LaunchSessionParams, FirstTurn) {
        let followup = followup::followup_for(self.session.harness, self.stage, &self.bodies);
        let first = FirstTurn {
            session_id: self.session.id.clone(),
            wire_prompt: self.wire_prompt,
            stage: Some(self.stage),
            prompt_name: self.prompt_name,
            client_message_id: self.client_message_id,
            attachments: self.attachments,
            followup,
        };
        let launch = LaunchSessionParams {
            session: self.session,
            project_path: self.project_path,
            model: self.model,
            effort: self.effort,
            permission_mode: self.permission_mode,
            resume: false,
            boundary_on_relaunch: false,
            max_budget_usd: None,
            extra_allowed_tools: self.extra_allowed_tools,
            extra_disallowed_tools: self.extra_disallowed_tools,
            report_only: self.report_only,
        };
        (launch, first)
    }
}

/// A new session's first send and the follow-up its stage asks for after it.
#[derive(Clone)]
struct FirstTurn {
    session_id: String,
    wire_prompt: String,
    stage: Option<Stage>,
    prompt_name: Option<String>,
    client_message_id: String,
    attachments: Vec<String>,
    followup: Option<Followup>,
}

pub struct LaunchSessionParams {
    pub session: Session,
    pub project_path: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub resume: bool,
    pub boundary_on_relaunch: bool,
    /// Claude's `--max-budget-usd`; other harnesses ignore it.
    pub max_budget_usd: Option<f64>,
    /// Claude allow rules on top of the stage's; other harnesses ignore them.
    pub extra_allowed_tools: Vec<String>,
    /// Claude deny rules on top of the stage's; other harnesses ignore them.
    pub extra_disallowed_tools: Vec<String>,
    /// Withholds Validate's thoughts edit rules from Claude.
    pub report_only: bool,
}

pub struct RewindSessionRequest {
    pub session: Session,
    pub workstream: Workstream,
    pub user_turn: u32,
    pub permission_mode: Option<PermissionMode>,
}

pub struct RewindSessionOutcome {
    pub session: Session,
    pub reach: RewindReach,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSession {
    pub session: Session,
    pub workstream: Workstream,
    /// Between turns with a background task still open. A server before 0.9.6 never says so.
    #[serde(default)]
    pub background_pending: bool,
    /// Its turn clock, context and task progress; an older server sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glance: Option<SessionGlance>,
}

/// What a send is checked against and attributed to; the check counts only other authors' turns.
#[derive(Debug, Clone, Default)]
pub struct SendContext {
    pub base_rev: Option<u64>,
    pub author: Option<ClientRef>,
    pub sender: Option<super::held::MessageSender>,
    pub now: bool,
    pub letter: bool,
    pub seat: Option<SeatClaim>,
    pub at_most: Option<PermissionMode>,
}

impl SendContext {
    pub(crate) fn answers(&self) -> Option<Answers> {
        let now = self.now;
        self.base_rev.map(|rev| Answers { rev, now })
    }
}

/// A turn the app sends on its own: a stage follow-up or a goal iteration.
pub(crate) struct AppTurn<'a> {
    pub text: &'a str,
    pub prompt_name: Option<&'a str>,
    pub author: Option<ClientRef>,
    /// Minted by the caller, so a goal's iteration row can exist before the message echoes.
    pub nonce: String,
    /// Applied under the same op lock, just before the send.
    pub collab_mode: Option<CollabMode>,
}

/// Proof that the session's op lock is held.
pub(crate) type OpGuard<'a> = tokio::sync::MutexGuard<'a, ()>;

impl SessionService<'_> {
    pub(crate) async fn live_driver(&self, session_id: &str) -> Option<Arc<dyn AgentDriver>> {
        self.runtime.session_registry.get(session_id).await
    }

    async fn require_live(&self, session_id: &str) -> Result<Arc<dyn AgentDriver>> {
        self.live_driver(session_id)
            .await
            .ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })
    }

    pub async fn is_live(&self, session_id: &str) -> bool {
        self.live_driver(session_id).await.is_some()
    }

    async fn live_on_current_settings(
        &self,
        session_id: &str,
        held: &OpGuard<'_>,
    ) -> Result<Arc<dyn AgentDriver>> {
        self.finish_asked_rewind(session_id).await?;
        let driver = self.require_live(session_id).await?;
        let lead_relaunch = match self
            .lead_sandbox_outdated(session_id, driver.as_ref())
            .await?
        {
            true => Some("its new write access"),
            false => self.lead_relaunch_due(session_id).await,
        };
        if let Some(why) = lead_relaunch
            && is_idle(&self.runtime.session_actors, session_id).await
        {
            tracing::info!("session {session_id}: relaunching the Lead for {why}");
            if let Err(e) = self.relaunch_in_place(session_id, true, held).await {
                self.end_kept_streams(session_id).await;
                return Err(e);
            }
            return self.require_live(session_id).await;
        }
        self.runtime
            .opencode
            .retire_server_with_old_keys(&self.runtime.paths.opencode_auth_file);
        if !driver.provider_settings_outdated()
            || !is_idle(&self.runtime.session_actors, session_id).await
        {
            return Ok(driver);
        }
        tracing::info!("session {session_id}: relaunching for the new provider settings");
        let ingress = self.runtime.session_actors.ingress(session_id).await;
        let notice = SessionEvent::Relaunched {
            quiet: true,
            reason: Some(RelaunchReason::ProviderSettings),
        };
        let _ = ingress.send(notice).await;
        if let Err(e) = self.relaunch_in_place(session_id, false, held).await {
            let failed = SessionEvent::ProtocolError {
                detail: "OpenCode did not restart with the new provider settings".into(),
                raw: e.to_string(),
            };
            let _ = ingress.send(failed).await;
            self.end_kept_streams(session_id).await;
            return Err(e);
        }
        self.require_live(session_id).await
    }

    /// Whether a codex Lead's sandbox no longer matches the worktrees it owns. It is rebuilt only
    /// between turns; mid-turn the guard hook already refuses what was taken away.
    async fn lead_sandbox_outdated(
        &self,
        session_id: &str,
        driver: &dyn AgentDriver,
    ) -> Result<bool> {
        let Some(active) = driver.lead_write_roots() else {
            return Ok(false);
        };
        let session = self.require_row(session_id).await?;
        let project = self
            .runtime
            .workstreams()
            .find(&session.workstream_id)
            .await?
            .project_path;
        let mode = self.permission_mode(session_id).await;
        let wanted = self
            .runtime
            .agent_control()
            .codex_sandbox_roots(session_id, &project, mode.unwrap_or(PermissionMode::Auto))
            .await?;
        Ok(active != wanted)
    }

    /// Why a Lead's harness should relaunch before its next turn: rules that changed since it
    /// launched, read here rather than watched, since only the next turn can use them.
    async fn lead_relaunch_due(&self, session_id: &str) -> Option<&'static str> {
        let launched = self
            .runtime
            .session_registry
            .lead_launch(session_id)
            .await?;
        if launched.restart_asked {
            return Some("a person's Restart");
        }
        let current = self.lead_prompt(&launched.project_path).await;
        (current != launched.prompt).then_some("its new rules")
    }

    async fn lead_prompt(&self, project_path: &str) -> String {
        let settings = self.runtime.settings.get().await.agent_control.lead();
        lead::prompt_for(&settings, project_path)
    }

    /// A person's Restart of a running Lead, resuming its conversation: now when no turn runs,
    /// otherwise before its next one. True when it relaunched now.
    pub(crate) async fn restart_lead(&self, session_id: &str, held: &OpGuard<'_>) -> Result<bool> {
        let registry = &self.runtime.session_registry;
        if registry.lead_launch(session_id).await.is_none() {
            return Err(CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            });
        }
        if !is_idle(&self.runtime.session_actors, session_id).await {
            registry.ask_lead_restart(session_id).await;
            return Ok(false);
        }
        if let Err(e) = self.relaunch_in_place(session_id, true, held).await {
            self.end_kept_streams(session_id).await;
            return Err(e);
        }
        Ok(true)
    }

    pub async fn send(
        &self,
        session_id: &str,
        text: &str,
        attached_docs: &[String],
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
        ctx: SendContext,
    ) -> Result<()> {
        plain_docs(attached_docs)?;
        let op = self.op_lock(session_id).await;
        let guard = op.lock().await;

        let prompt = pipeline::append_docs(text.to_string(), attached_docs);
        let driver = self.live_on_current_settings(session_id, &guard).await?;

        // WHY: a desktop whose link dropped before the reply sends the message again. Another
        // Lead's message was shown before a crash and is still unread, so only this harness counts.
        let letter = client_message_id.filter(|_| ctx.letter);
        if let Some(id) = client_message_id {
            let taken = match ctx.letter {
                true => {
                    let registry = &self.runtime.session_registry;
                    registry.was_handed(session_id, id).await
                }
                false => {
                    self.runtime.session_actors.took_in(session_id, id).await
                        || super::held::is_known(self.runtime, session_id, id).await
                }
            };
            if taken {
                return Ok(());
            }
        }
        // WHY: taking the seat waits for this lock, so a refusal that moves nothing comes first.
        if let Some(most) = ctx.at_most {
            drop(self.runs_within(session_id, most).await?);
        }
        let shown = match letter {
            Some(id) => super::held::is_shown(self.runtime, session_id, id).await,
            None => false,
        };
        let nonce = self
            .reserve_turn(session_id, client_message_id, &ctx, shown)
            .await?;
        // A session someone is still talking to belongs back in the list.
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let listed = match &ctx.seat {
            Some(seat) => self.runtime.agent_control().take_claimed_seat(seat).await,
            None => blocking(move || db.relist_session(&id)).await,
        };
        if let Err(e) = listed {
            // The driver never ran, so no UserMessage will release it.
            if let Some(nonce) = &nonce {
                self.runtime
                    .session_actors
                    .release_user_turn(session_id, nonce.clone())
                    .await;
            }
            return Err(e);
        }
        let (prompt, cleared) = match letter {
            Some(id) => match self.open_letter(session_id, id).await {
                Ok((text, cleared)) => (text, Some(cleared)),
                Err(e) => {
                    self.runtime
                        .session_actors
                        .release_user_turn(session_id, id.to_string())
                        .await;
                    return Err(e);
                }
            },
            None => (prompt, None),
        };
        let within = match ctx.at_most {
            Some(most) => match self.runs_within(session_id, most).await {
                Ok(within) => Some(within),
                Err(e) => {
                    if let Some(nonce) = nonce {
                        let actors = &self.runtime.session_actors;
                        actors.release_user_turn(session_id, nonce).await;
                    }
                    return Err(e);
                }
            },
            None => None,
        };
        let by_agent = ctx.author.as_ref().is_some_and(ClientRef::is_agent);
        let held = match (&nonce, ctx.author) {
            (Some(nonce), Some(author)) if by_agent || driver.tells_reads() => {
                let hold = super::held::Hold {
                    nonce,
                    text: &prompt,
                    prompt_name,
                    attachments: attached_docs,
                    author: Some(author),
                    sender: ctx.sender,
                    from_person: !by_agent,
                };
                super::held::hold(self.runtime, session_id, hold).await;
                Some(nonce)
            }
            _ => None,
        };
        // A relaunch's resend may have given this harness the row first.
        if let Some(nonce) = held.filter(|_| by_agent)
            && !self
                .runtime
                .session_registry
                .claim(session_id, &driver, nonce)
                .await
        {
            return Ok(());
        }
        self.runtime.session_actors.sent_docs.record(
            session_id,
            nonce.as_deref().or(client_message_id),
            &prompt,
            attached_docs,
        );
        let message = Message {
            text: &prompt,
            prompt_name,
            client_message_id: nonce.as_deref().or(client_message_id),
        };
        let sent = if ctx.now {
            self.runtime
                .session_actors
                .note_cut(session_id, CutBy::SendNow)
                .await;
            driver.send_now(message)
        } else if by_agent {
            driver.send_user_turn(message.text, None, prompt_name, message.client_message_id)
        } else {
            driver.send_next_step(message)
        };
        drop((cleared, within));
        if sent.is_err() {
            self.runtime.session_actors.sent_docs.take(
                session_id,
                nonce.as_deref().or(client_message_id),
                &prompt,
            );
        }
        if let (Err(_), Some(nonce)) = (&sent, held) {
            let registry = &self.runtime.session_registry;
            registry.unclaim(session_id, nonce).await;
            super::held::release(self.runtime, session_id, nonce).await;
        }
        if let (Ok(()), Some(nonce)) = (&sent, held) {
            let still_live = self
                .live_driver(session_id)
                .await
                .is_some_and(|live| Arc::ptr_eq(&live, &driver));
            if !still_live {
                super::held::recover_late_hold(self.runtime, session_id, nonce).await;
            }
        }
        if let (Err(CoreError::SessionNotFound { .. }), Some(nonce)) = (&sent, nonce) {
            self.runtime
                .session_actors
                .release_user_turn(session_id, nonce)
                .await;
        }
        if sent.is_ok()
            && !ctx.letter
            && !prompt_name.is_some_and(pipeline::is_system_prompt)
            && !pipeline::from_hyprlayer(text)
            && let Ok(Some(session)) = self.get(session_id).await
            && let Err(e) = self
                .runtime
                .workstreams()
                .resume_building_from_message(
                    &session.workstream_id,
                    session.stage,
                    session.spawn_parent(),
                    text,
                )
                .await
        {
            tracing::warn!(
                "workstream {}: stage not reverted: {e}",
                session.workstream_id
            );
        }
        sent
    }

    // WHY: the guard keeps the mode from rising between this check and the harness taking the message.
    async fn runs_within(
        &self,
        session_id: &str,
        most: PermissionMode,
    ) -> Result<tokio::sync::RwLockReadGuard<'_, ()>> {
        let steady = self.runtime.lead_clearance.read().await;
        match self.permission_mode(session_id).await {
            Some(mode) if lower(mode, most) != mode => Err(CoreError::LeadModeHigher),
            _ => Ok(steady),
        }
    }

    async fn open_letter(&self, session_id: &str, id: &str) -> Result<(String, ClearedLetter)> {
        let control = self.runtime.agent_control();
        let gone = || CoreError::LeadThreadInvalid {
            detail: "that message is gone".into(),
        };
        let cleared = control
            .clear_letter(session_id, id)
            .await?
            .ok_or_else(gone)?;
        let text = control.compose(&cleared, session_id).await?;
        Ok((text, cleared))
    }

    /// The one send path for app-originated turns. Held until claude takes it in: unlike a goal
    /// iteration or a restart wake, nothing else would send it again.
    pub(crate) async fn send_app_turn(&self, session_id: &str, turn: AppTurn<'_>) -> Result<()> {
        let op = self.op_lock(session_id).await;
        let guard = op.lock().await;
        let nonce = turn.nonce.clone();
        let hold = super::held::Hold {
            nonce: &nonce,
            text: turn.text,
            prompt_name: turn.prompt_name,
            attachments: &[],
            author: turn.author.clone(),
            sender: None,
            from_person: false,
        };
        super::held::hold(self.runtime, session_id, hold).await;
        let sent = self.send_app_turn_held(session_id, turn, &guard).await;
        if sent.is_err() {
            super::held::release(self.runtime, session_id, &nonce).await;
        }
        sent
    }

    /// For a caller holding the op lock. Always reserved, author or not, so another client's send waits until this one lands.
    pub(crate) async fn send_app_turn_held(
        &self,
        session_id: &str,
        turn: AppTurn<'_>,
        held: &OpGuard<'_>,
    ) -> Result<()> {
        let driver = self.live_on_current_settings(session_id, held).await?;
        let nonce = turn.nonce.clone();
        // The relaunch that may have just happened resends what is held, this turn included.
        if !self
            .runtime
            .session_registry
            .claim(session_id, &driver, &nonce)
            .await
        {
            return Ok(());
        }
        let sent = self.give_turn(session_id, &driver, turn).await;
        if sent.is_err() {
            self.runtime
                .session_registry
                .unclaim(session_id, &nonce)
                .await;
        }
        sent
    }

    /// Sends a message already held for the session, unless its live harness has it or it was
    /// read or moved meanwhile.
    pub(super) async fn send_held(&self, session_id: &str, message: HeldMessage) -> Result<()> {
        let op = self.op_lock(session_id).await;
        let guard = op.lock().await;
        let (db, sid) = (self.runtime.db.clone(), session_id.to_string());
        let still_held = blocking(move || db.held_messages(&sid))
            .await?
            .iter()
            .any(|held| held.nonce == message.nonce);
        if !still_held {
            return Ok(());
        }
        let nonce = message.nonce.clone();
        let turn = AppTurn {
            text: &message.text,
            prompt_name: message.prompt_name.as_deref(),
            author: message.author,
            nonce: message.nonce,
            collab_mode: None,
        };
        let sent = self.send_app_turn_held(session_id, turn, &guard).await;
        if sent.is_err() {
            // Left reserved, the session would read as busy and a retry would wait it out.
            self.runtime
                .session_actors
                .release_user_turn(session_id, nonce)
                .await;
        }
        sent
    }

    async fn give_turn(
        &self,
        session_id: &str,
        driver: &Arc<dyn AgentDriver>,
        turn: AppTurn<'_>,
    ) -> Result<()> {
        let shown = super::held::is_shown(self.runtime, session_id, &turn.nonce).await;
        self.runtime
            .session_actors
            .reserve_user_turn(session_id, turn.nonce.clone(), None, turn.author, shown)
            .await?;
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        if let Err(e) = blocking(move || db.relist_session(&id)).await {
            // The driver never ran, so no UserMessage will release it.
            self.runtime
                .session_actors
                .release_user_turn(session_id, turn.nonce)
                .await;
            return Err(e);
        }
        if let Some(mode) = turn.collab_mode {
            driver.set_collab_mode(Some(mode));
        }
        let sent = driver.send_user_turn(turn.text, None, turn.prompt_name, Some(&turn.nonce));
        if let Err(CoreError::SessionNotFound { .. }) = &sent {
            self.runtime
                .session_actors
                .release_user_turn(session_id, turn.nonce)
                .await;
        }
        sent
    }

    /// Reserves a checked or attributed send under a nonce the actor can match.
    async fn reserve_turn(
        &self,
        session_id: &str,
        client_message_id: Option<&str>,
        ctx: &SendContext,
        replay: bool,
    ) -> Result<Option<String>> {
        if ctx.base_rev.is_none() && ctx.author.is_none() && !replay {
            return Ok(None);
        }
        let nonce =
            client_message_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
        self.runtime
            .session_actors
            .reserve_user_turn(
                session_id,
                nonce.clone(),
                ctx.answers(),
                ctx.author.clone(),
                replay,
            )
            .await?;
        Ok(Some(nonce))
    }

    pub async fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.require_live(session_id)
            .await?
            .respond_permission(request_id, allow, message)
    }

    pub async fn answer(
        &self,
        session_id: &str,
        request_id: &str,
        answers: QuestionAnswers,
    ) -> Result<()> {
        self.require_live(session_id)
            .await?
            .answer_question(request_id, answers)
    }

    pub async fn interrupt(&self, session_id: &str) -> Result<()> {
        self.interrupt_marking(session_id, CutBy::User, None)
            .await
            .map(|_| ())
    }

    pub async fn send_queued_now(&self, session_id: &str) -> Result<()> {
        let driver = self.require_live(session_id).await?;
        self.runtime
            .session_actors
            .note_cut(session_id, CutBy::SendNow)
            .await;
        driver.send_waiting_now()
    }

    /// `on_cut` hears the turn the interrupt cuts before the harness does; the cut turn's start
    /// comes back.
    pub(crate) async fn interrupt_marking(
        &self,
        session_id: &str,
        by: CutBy,
        on_cut: Option<super::OnCut>,
    ) -> Result<Option<f64>> {
        tracing::info!("session {session_id}: interrupt requested");
        let driver = self.require_live(session_id).await?;
        self.runtime.goals().note_user_interrupt(session_id).await;
        self.runtime
            .session_actors
            .cut(session_id, driver, Halt::Interrupt(by), on_cut)
            .await
    }

    /// False once the harness took the message in, or when it cannot withdraw one.
    pub async fn cancel_queued_message(
        &self,
        session_id: &str,
        client_message_id: &str,
    ) -> Result<bool> {
        let driver = self.require_live(session_id).await?;
        let withdrawn = driver.cancel_queued_message(client_message_id).await?;
        if withdrawn {
            self.runtime
                .session_actors
                .log(session_id, agent::withdrawn(client_message_id))
                .await;
        }
        Ok(withdrawn)
    }

    pub async fn kill(&self, session_id: &str) -> Result<()> {
        self.kill_as(session_id, false, None).await
    }

    /// Like `interrupt_marking`, for a kill.
    pub(crate) async fn kill_marking(
        &self,
        session_id: &str,
        on_cut: Option<super::OnCut>,
    ) -> Result<()> {
        self.kill_as(session_id, false, on_cut).await
    }

    /// A person's kill, which agents' revives then leave alone.
    pub async fn stop_by_person(&self, session_id: &str) -> Result<()> {
        self.kill_as(session_id, true, None).await
    }

    async fn kill_as(
        &self,
        session_id: &str,
        by_person: bool,
        on_cut: Option<super::OnCut>,
    ) -> Result<()> {
        tracing::info!("session {session_id}: kill requested");
        let driver = match self
            .runtime
            .session_registry
            .mark_stopping(session_id)
            .await
        {
            MarkStopping::Killing {
                driver,
                was_running,
            } => Some((driver, was_running)),
            MarkStopping::CancelledWaiting => None,
            MarkStopping::NotFound => {
                return Err(CoreError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }
        };
        if by_person {
            let (db, id) = (self.runtime.db.clone(), session_id.to_string());
            if let Err(err) = blocking(move || db.set_session_person_stopped(&id, true)).await {
                if let Some((driver, true)) = &driver {
                    self.runtime
                        .session_registry
                        .restore_running(session_id, driver)
                        .await;
                }
                return Err(err);
            }
        }
        self.runtime.goals().note_session_killed(session_id).await;
        match driver {
            Some((driver, _)) => self
                .runtime
                .session_actors
                .cut(session_id, driver, Halt::Kill, on_cut)
                .await
                .map(|_| ()),
            None => Ok(()),
        }
    }

    /// The OpenCode check folded in from the shell (ADR-0009): a running
    /// server's own registry decides which models exist.
    pub async fn set_model(&self, session_id: &str, model: Option<String>) -> Result<()> {
        let row = {
            let (db, id) = (self.runtime.db.clone(), session_id.to_string());
            blocking(move || db.get_session(&id)).await?
        };
        let (model, snapshot_json) = match row.as_ref() {
            Some(session) if session.agent_key.is_some() => {
                let mut snap = self.require_chat_agent_snapshot(session).await?;
                let explicit_default = is_explicit_default_model(model.as_deref());
                let next_model = if explicit_default { None } else { model };
                let use_default = explicit_default || next_model.is_none();
                let updated = match snap.as_mut() {
                    Some(s) if s.use_default_model != use_default => {
                        s.use_default_model = use_default;
                        Some(
                            serde_json::to_string(s)
                                .map_err(|e| CoreError::Io(std::io::Error::other(e)))?,
                        )
                    }
                    _ => None,
                };
                (next_model, updated)
            }
            _ => (model, None),
        };
        if let Some(model_id) = model.as_deref() {
            let session = row.ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
            self.check_model(session.harness, model_id).await?;
        }
        // opencode and codex report a model only at spawn, so a relaunch reads the switch from the row.
        let (db, id, stored) = (
            self.runtime.db.clone(),
            session_id.to_string(),
            model.clone(),
        );
        blocking(move || {
            db.set_session_model(&id, stored.as_deref())?;
            if let Some(raw) = snapshot_json.as_deref() {
                db.set_session_agent_snapshot(&id, raw)?;
            }
            Ok(())
        })
        .await?;
        if let Some(driver) = self.live_driver(session_id).await {
            driver.set_model(model);
        }
        Ok(())
    }

    async fn check_model(&self, harness: Harness, model_id: &str) -> Result<()> {
        if harness != Harness::Opencode {
            return Ok(());
        }
        if !opencode_model_is_supported(model_id) {
            return Err(CoreError::OpencodeProviderUnsupported);
        }
        if let Some(server) = self.runtime.providers().opencode_server_if_running().await
            && server.knows_model(model_id).await == Some(false)
        {
            return Err(CoreError::OpencodeModelUnavailable {
                model: model_id.to_string(),
            });
        }
        Ok(())
    }

    /// Only a start that never launched: a conversation that ran lives in its harness.
    pub async fn set_harness(
        &self,
        session_id: &str,
        harness: Harness,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<()> {
        let op = self.op_lock(session_id).await;
        let _held = op.lock().await;
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let (log, row) = blocking(move || Ok((db.session_log(&id)?, db.get_session(&id)?))).await?;
        let snapshot = match row.as_ref() {
            Some(session) => self.require_chat_agent_snapshot(session).await?,
            None => None,
        };
        if self.runtime.session_registry.has_process(session_id).await || !owes_first_turn(&log) {
            return Err(CoreError::SessionLaunched {
                session_id: session_id.to_string(),
            });
        }
        let (model, effort, updated_snapshot) = match snapshot {
            Some(mut snap) => {
                let effective_mode = row
                    .as_ref()
                    .and_then(|r| r.requested_permission_mode)
                    .or_else(|| snap.permission_mode_for(harness))
                    .unwrap_or_else(|| {
                        let stage = row.as_ref().map_or(Stage::General, |r| r.stage);
                        pipeline::policy_for(stage).permission_mode
                    });
                check_provider_protections_for_mode(
                    &snap.name,
                    &snap.protection_policy(),
                    harness,
                    Some(effective_mode),
                    std::env::consts::OS,
                )?;
                let settings = self.runtime.settings.get().await;
                let explicit_default = is_explicit_default_model(model.as_deref());
                let resolved_model = if explicit_default {
                    None
                } else {
                    model
                        .filter(|m| !m.trim().is_empty())
                        .or_else(|| snap.model_for(harness))
                        .or_else(|| provider_default_model(&settings.providers, harness))
                };
                let resolved_effort = effort
                    .filter(|e| !e.trim().is_empty())
                    .or_else(|| snap.effort_for(harness, resolved_model.as_deref()))
                    .or_else(|| {
                        provider_default_effort(
                            &settings.providers,
                            harness,
                            resolved_model.as_deref(),
                        )
                    });
                let updated = if snap.use_default_model != explicit_default {
                    snap.use_default_model = explicit_default;
                    Some(
                        serde_json::to_string(&snap)
                            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?,
                    )
                } else {
                    None
                };
                (resolved_model, resolved_effort, updated)
            }
            None => (model, effort, None),
        };
        if let Some(model_id) = model.as_deref() {
            self.check_model(harness, model_id).await?;
        }
        let clear_agent_auto = harness == Harness::Opencode
            && row.as_ref().is_some_and(|s| {
                s.requested_permission_mode == Some(PermissionMode::Auto)
                    && s.permission_mode_origin == Some(PermissionModeOrigin::Agent)
            });
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || {
            db.set_session_harness(&id, harness, model.as_deref(), effort.as_deref())?;
            if let Some(raw) = updated_snapshot.as_deref() {
                db.set_session_agent_snapshot(&id, raw)?;
            }
            if clear_agent_auto {
                db.set_session_requested_permission_mode(&id, None, None)?;
            }
            Ok(())
        })
        .await
    }

    pub async fn set_effort(&self, session_id: &str, effort: Option<String>) -> Result<()> {
        let (db, id, stored) = (
            self.runtime.db.clone(),
            session_id.to_string(),
            effort.clone(),
        );
        blocking(move || db.set_session_effort(&id, stored.as_deref())).await?;
        if let Some(driver) = self.live_driver(session_id).await {
            driver.set_effort(effort);
        }
        Ok(())
    }

    pub async fn set_permission_mode(
        &self,
        session_id: &str,
        mode: Option<PermissionMode>,
    ) -> Result<()> {
        let driver = self.require_live(session_id).await?;
        let row = self.require_row(session_id).await?;
        let effective_mode =
            mode.unwrap_or_else(|| pipeline::policy_for(row.stage).permission_mode);
        if let Some(snap) = self.require_chat_agent_snapshot(&row).await? {
            check_provider_protections_for_mode(
                &snap.name,
                &snap.protection_policy(),
                row.harness,
                Some(effective_mode),
                std::env::consts::OS,
            )?;
        }
        let prev_requested = row.requested_permission_mode;
        let prev_origin = row.permission_mode_origin;
        let next_origin = row
            .agent_key
            .is_some()
            .then_some(PermissionModeOrigin::Person);
        let _changing = self.changing_clearance(row.lead).await;
        // Ahead of the switch, so the harness's report of it is read against what was asked.
        let (db, id, requested) = (self.runtime.db.clone(), session_id.to_string(), mode);
        blocking(move || db.set_session_requested_permission_mode(&id, requested, next_origin))
            .await?;
        let mode = mode.unwrap_or_else(|| pipeline::policy_for(row.stage).permission_mode);
        let prev_mode = self
            .runtime
            .session_registry
            .permission_mode(session_id)
            .await;
        self.runtime
            .session_registry
            .set_permission_mode(session_id, mode)
            .await;
        if let Err(err) = driver.set_permission_mode(mode).await {
            self.runtime
                .session_registry
                .restore_permission_mode(session_id, prev_mode)
                .await;
            let (db, id) = (self.runtime.db.clone(), session_id.to_string());
            if let Err(rollback_err) = blocking(move || {
                db.set_session_requested_permission_mode(&id, prev_requested, prev_origin)
            })
            .await
            {
                tracing::warn!(
                    "session {session_id}: restoring requested permission mode failed: {rollback_err}"
                );
            }
            return Err(err);
        }
        if row.lead {
            let registry = &self.runtime.session_registry;
            registry.choose_lead_mode(session_id, mode).await;
        }
        Ok(())
    }

    pub async fn note_mode_asked(&self, session: &Session, asked: Option<PermissionMode>) {
        if let Some(mode) =
            asked.filter(|_| session.lead && asked != session.requested_permission_mode)
        {
            let _changing = self.runtime.lead_clearance.write().await;
            let registry = &self.runtime.session_registry;
            registry.choose_lead_mode(&session.id, mode).await;
        }
    }

    async fn changing_clearance(
        &self,
        lead: bool,
    ) -> Option<tokio::sync::RwLockWriteGuard<'_, ()>> {
        match lead {
            true => Some(self.runtime.lead_clearance.write().await),
            false => None,
        }
    }

    pub async fn permission_mode(&self, session_id: &str) -> Option<PermissionMode> {
        self.runtime
            .session_registry
            .permission_mode(session_id)
            .await
    }

    pub async fn op_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.runtime.session_registry.op_lock(session_id).await
    }

    pub async fn list_active_ids(&self) -> Vec<String> {
        self.runtime.session_registry.live_ids().await
    }

    /// `Ok(None)` for a session id with no stored row — callers decide whether
    /// that is an error, because a session that has ended is expected in some
    /// commands and a failure in others.
    pub async fn get(&self, session_id: &str) -> Result<Option<Session>> {
        let id = session_id.to_string();
        let db = self.runtime.db.clone();
        let mut session = blocking(move || db.get_session(&id)).await?;
        if let Some(s) = session.as_mut()
            && s.agent_key.is_some()
        {
            self.fill_agent_exists(std::slice::from_mut(s), None).await;
        }
        Ok(session)
    }

    async fn fill_agent_exists(&self, sessions: &mut [Session], project_path: Option<&str>) {
        if !sessions.iter().any(|s| s.agent_key.is_some()) {
            return;
        }
        let home = self.runtime.environment.home_dir.clone();
        let store_root = self.agent_store_root();
        let mut by_ws: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::new();
        for (idx, session) in sessions.iter().enumerate() {
            if session.agent_key.is_some() {
                by_ws
                    .entry(session.workstream_id.clone())
                    .or_default()
                    .push(idx);
            }
        }
        for (ws_id, indices) in by_ws {
            let proj = match project_path {
                Some(p) => Some(PathBuf::from(p)),
                None => self
                    .runtime
                    .workstreams()
                    .find(&ws_id)
                    .await
                    .ok()
                    .map(|w| PathBuf::from(w.project_path)),
            };
            let cwd = PathBuf::from(&sessions[indices[0]].cwd);
            let h = home.clone();
            let store = store_root.clone();
            let agents = blocking(move || {
                Ok(crate::agents::list_claude_agents(
                    Some(&cwd),
                    Some(&h),
                    store.as_deref(),
                ))
            })
            .await
            .unwrap_or_default();
            for idx in indices {
                if let Some(key) = sessions[idx].agent_key.as_deref() {
                    sessions[idx].agent_exists =
                        Some(agent_exists_in_list(&agents, key, proj.as_deref()));
                }
            }
        }
    }

    fn agent_store_root(&self) -> Option<PathBuf> {
        self.runtime
            .paths
            .hyprlayer_config_file
            .parent()
            .map(|dir| dir.join("agents"))
    }

    async fn require_chat_agent_snapshot(
        &self,
        session: &Session,
    ) -> Result<Option<ChatAgentSnapshot>> {
        if session.agent_key.is_none() {
            return Ok(None);
        }
        let db = self.runtime.db.clone();
        let sid = session.id.clone();
        let name = session.agent_name.clone().unwrap_or_else(|| "agent".into());
        blocking(move || db.require_session_agent_snapshot(&sid, &name))
            .await
            .map(Some)
    }

    async fn require_agent_bypass_worktree(&self, agent_name: &str, cwd: &Path) -> Result<()> {
        let Ok(git) = self.runtime.binaries.require(BinaryKind::Git).await else {
            return Err(CoreError::ChatAgentBypassOutsideWorktree {
                name: agent_name.to_string(),
            });
        };
        let search = self.runtime.binaries.augmented_path().await;
        if is_linked_git_worktree(&git, &search, cwd).await {
            Ok(())
        } else {
            Err(CoreError::ChatAgentBypassOutsideWorktree {
                name: agent_name.to_string(),
            })
        }
    }

    /// A blank title clears the row rather than storing whitespace; a missing
    /// session id updates nothing and succeeds.
    pub async fn set_title(&self, session_id: &str, title: Option<String>) -> Result<()> {
        let title = title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let id = session_id.to_string();
        let db = self.runtime.db.clone();
        blocking(move || db.set_session_title(&id, title.as_deref())).await
    }

    /// Only an idle or exited session can be archived; unarchiving always works.
    pub async fn set_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        let _one_lead = match archived {
            true => None,
            false => {
                let session_id = session_id.to_string();
                self.runtime
                    .agent_control()
                    .hold_lead_of(&AgentCaller::Session { session_id })
                    .await?
            }
        };
        let op = self.op_lock(session_id).await;
        let _op_guard = op.lock().await;
        let mut session = self.require_row(session_id).await?;
        if archived {
            self.refuse_live_goal(session_id).await?;
            let has_process = self.runtime.session_registry.has_process(session_id).await;
            let live = self.is_live(session_id).await;
            let live_busy = has_process
                && (!live
                    || session.lead
                    || !is_idle(&self.runtime.session_actors, session_id).await
                    || matches!(
                        session.state,
                        SessionState::Starting
                            | SessionState::AwaitingPermission
                            | SessionState::AwaitingQuestion
                    )
                    || self.background_pending(session_id).await?);
            if session.working || live_busy {
                return Err(CoreError::SessionBusy {
                    session_id: session_id.to_string(),
                });
            }
            if has_process {
                self.end_idle_for_archive(&session).await?;
                session.state = SessionState::Idle;
            }
        }
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        match session.lead && !archived {
            true => self.runtime.agent_control().restore_lead(&session).await?,
            false => blocking(move || db.set_session_archived(&id, archived)).await?,
        }
        if archived {
            self.runtime
                .session_actors
                .sent_docs
                .forget_session(session_id);
            if session.lead {
                self.remove_lead_dirs(&session).await;
            }
        }
        self.announce(session);
        Ok(())
    }

    async fn end_idle_for_archive(&self, session: &Session) -> Result<()> {
        let Some((driver, exited)) = self
            .runtime
            .session_registry
            .mark_stopping_any(&session.id, true)
            .await
        else {
            return Ok(());
        };
        tracing::info!("session {}: ending its idle harness on archive", session.id);
        if let Err(e) = self
            .runtime
            .session_actors
            .settle_on_detach(&session.id)
            .await
        {
            tracing::warn!(
                "session {}: its row keeps the harness's last state: {e}",
                session.id
            );
        }
        if !self.end_harness(&session.id, &driver, exited).await {
            return Err(CoreError::HarnessStillRunning {
                binary: session.harness.as_str().into(),
            });
        }
        super::held::report_undelivered(
            self.runtime,
            &session.id,
            false,
            "the session was archived before it read it",
        )
        .await;
        Ok(())
    }

    /// Removes an archived, exited session and its log for every client.
    pub async fn delete(&self, session_id: &str) -> Result<()> {
        let op = self.op_lock(session_id).await;
        let _op_guard = op.lock().await;
        let session = self.require_row(session_id).await?;
        self.refuse_live_goal(session_id).await?;
        if session.archived_at.is_none() {
            return Err(CoreError::SessionNotArchived {
                session_id: session_id.to_string(),
            });
        }
        if session.working || self.runtime.session_registry.has_process(session_id).await {
            return Err(CoreError::SessionBusy {
                session_id: session_id.to_string(),
            });
        }
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || db.delete_session(&id)).await?;
        self.remove_lead_dirs(&session).await;
        self.runtime.agent_links.unlink(session_id);
        self.runtime.session_actors.remove(session_id).await;
        self.announce(session);
        Ok(())
    }

    /// A harness still running holds its directories; the next start prunes them instead.
    async fn remove_lead_dirs(&self, session: &Session) {
        if (!session.lead && session.agent_key.is_none())
            || self.runtime.session_registry.has_process(&session.id).await
        {
            return;
        }
        let (data, id) = (self.runtime.paths.app_data_dir.clone(), session.id.clone());
        let removed = blocking(move || {
            lead_dirs::remove(&data, &id);
            Ok(())
        })
        .await;
        if let Err(e) = removed {
            tracing::warn!("session {}: its directories stay: {e}", session.id);
        }
    }

    /// Removes a session whose harness never started and that no client was handed.
    pub(crate) async fn discard_unlaunched(&self, session: &Session) {
        self.runtime.agent_links.unlink(&session.id);
        let (db, id) = (self.runtime.db.clone(), session.id.clone());
        if let Err(e) = blocking(move || db.delete_session(&id)).await {
            tracing::warn!("session {}: its unlaunched row stays: {e}", session.id);
            return;
        }
        self.runtime.session_actors.remove(&session.id).await;
        self.announce(session.clone());
    }

    /// Archiving or deleting a session would strand its goal's runner.
    async fn refuse_live_goal(&self, session_id: &str) -> Result<()> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        match blocking(move || db.live_goal_for_session(&id)).await? {
            Some(_) => Err(CoreError::GoalActive {
                session_id: session_id.to_string(),
            }),
            None => Ok(()),
        }
    }

    async fn require_row(&self, session_id: &str) -> Result<Session> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || db.get_session(&id))
            .await?
            .ok_or_else(|| CoreError::SessionNotFound {
                session_id: session_id.to_string(),
            })
    }

    /// Clients refetch session lists on any lifecycle event.
    fn announce(&self, session: Session) {
        let _ = self.runtime.events.send(RuntimeEvent::SessionLifecycle {
            session_id: session.id,
            workstream_id: session.workstream_id,
            state: session.state,
        });
    }

    /// Also queues untitled sessions for a title, so only workstreams a client
    /// actually opens pay for backfill.
    pub async fn list(&self, workstream_id: &str) -> Result<Vec<Session>> {
        let id = workstream_id.to_string();
        let db = self.runtime.db.clone();
        let mut sessions = blocking(move || db.list_sessions(&id)).await?;
        self.fill_agent_exists(&mut sessions, None).await;
        // A preview means there is user text to title from.
        for session in sessions.iter().rev() {
            if session.title.is_none() && session.preview.is_some() && session.archived_at.is_none()
            {
                self.runtime.session_titler.enqueue(&session.id, false);
            }
        }
        Ok(sessions)
    }

    /// `None` when recaps are off or the last turn did nothing worth recapping.
    pub async fn recap(&self, session_id: &str) -> Result<Option<String>> {
        let settings = self.runtime.settings.get().await;
        if !settings.recaps.enabled {
            return Ok(None);
        }
        let id = session_id.to_string();
        let db = self.runtime.db.clone();
        // Only the last turn: from its user message on.
        let tail = blocking(move || {
            let turns = db.count_user_messages(&id)?;
            let from = db.nth_user_message_seq(&id, turns)?;
            db.session_log_after(&id, from.map(|seq| seq - 1))
        })
        .await?;
        let events: Vec<SessionEvent> = tail.into_iter().map(|e| e.event).collect();
        let Some(excerpt) = recap::recap_excerpt(&events) else {
            return Ok(None);
        };
        let model = settings.tab_titles.effective_model(&settings.providers);
        let reply = self
            .runtime
            .providers()
            .one_shot(
                model,
                recap::RECAP_SYSTEM,
                &recap::recap_prompt(&excerpt),
                recap::RECAP_TIMEOUT,
            )
            .await?;
        let text = reply.text.trim();
        Ok((!text.is_empty()).then(|| text.to_string()))
    }

    pub async fn log(&self, session_id: &str) -> Result<Vec<SessionLogEntry>> {
        let id = session_id.to_string();
        let db = self.runtime.db.clone();
        blocking(move || db.session_log(&id)).await
    }

    /// Every live session with its workstream, newest first. Ids whose session
    /// or workstream row has since been deleted are skipped rather than failing
    /// the whole listing.
    pub async fn list_active(&self) -> Result<Vec<ActiveSession>> {
        let ids = self.list_active_ids().await;
        let actors = &self.runtime.session_actors;
        actors.retain_glances(&ids);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.runtime.db.clone();
        let mut active = blocking(move || {
            let mut out = Vec::new();
            for id in ids {
                let Some(session) = db.get_session(&id)? else {
                    continue;
                };
                let Some(workstream) = db.get_workstream(&session.workstream_id)? else {
                    continue;
                };
                out.push(ActiveSession {
                    session,
                    workstream,
                    background_pending: false,
                    glance: None,
                });
            }
            out.sort_by(|a, b| {
                b.session
                    .started_at
                    .partial_cmp(&a.session.started_at)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            Ok(out)
        })
        .await?;
        for a in active.iter_mut() {
            a.glance = actors.glance(&a.session.id);
            // WHY: the log ends at a cut turn's end until the message it was cut for opens the next.
            a.session.working |= a
                .glance
                .as_ref()
                .is_some_and(|glance| glance.turn_started_at.is_some());
        }
        for a in active.iter_mut().filter(|a| !a.session.working) {
            a.background_pending = self.background_pending(&a.session.id).await?;
        }
        if active.iter().any(|a| a.session.agent_key.is_some()) {
            let mut rows: Vec<Session> = active.iter().map(|a| a.session.clone()).collect();
            self.fill_agent_exists(&mut rows, None).await;
            for (entry, row) in active.iter_mut().zip(rows) {
                entry.session.agent_exists = row.agent_exists;
            }
        }
        Ok(active)
    }

    /// Read from the whole log, so only again once the log has grown.
    pub(crate) async fn background_pending(&self, session_id: &str) -> Result<bool> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let seq = blocking(move || db.next_session_seq(&id)).await?;
        let registry = &self.runtime.session_registry;
        if let Some(known) = registry.background(session_id, seq).await {
            return Ok(known);
        }
        let pending = !open_background_tasks(&self.log(session_id).await?).is_empty();
        registry.set_background(session_id, seq, pending).await;
        Ok(pending)
    }

    pub async fn attach(
        &self,
        session_id: &str,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        self.runtime
            .session_actors
            .attach(session_id, echo_user_messages)
            .await
    }

    pub async fn log_after(
        &self,
        session_id: &str,
        epoch: u64,
        after_seq: Option<i64>,
    ) -> Result<Vec<SessionLogEntry>> {
        self.runtime
            .session_actors
            .log_after(session_id, epoch, after_seq)
            .await
    }

    /// Resumes a lagged reader: everything persisted after `after_seq`, plus a
    /// live attachment that starts exactly where that replay ends.
    pub async fn attach_after(
        &self,
        session_id: &str,
        epoch: u64,
        after_seq: Option<i64>,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        self.runtime
            .session_actors
            .attach_after(session_id, epoch, after_seq, echo_user_messages)
            .await
    }

    /// The cursor-verified replay and a live attachment from that row, in one
    /// actor turn: closes the gap between a client's log read and its attach.
    pub async fn attach_from(
        &self,
        session_id: &str,
        cursor: LogCursor,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        self.runtime
            .session_actors
            .attach_from(session_id, cursor, echo_user_messages)
            .await
    }

    pub async fn list_turns(
        &self,
        session_id: &str,
        cursor: LogCursor,
        limit: u32,
        caller: Option<&str>,
    ) -> Result<SessionTurns> {
        // A tail read shows the asks the harness waits on, which may be older than its page.
        let driver = match cursor {
            LogCursor::Tail => self.live_driver(session_id).await,
            _ => None,
        };
        let open = driver
            .as_ref()
            .and_then(|d| d.pending_requests())
            .unwrap_or_default();
        let mut turns = self
            .runtime
            .session_actors
            .list_turns(session_id, cursor, limit, caller.map(str::to_string), open)
            .await?;
        // Read after the page, so an ask in it that is missing here was answered.
        turns.open_request_ids = driver.and_then(|d| d.pending_requests());
        Ok(turns)
    }

    pub async fn context(&self, session_id: &str) -> Result<Option<SessionContext>> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || db.session_context(&id)).await
    }

    pub async fn context_breakdown(&self, session_id: &str) -> Result<Option<ContextBreakdown>> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || db.context_breakdown(&id)).await
    }

    pub async fn refresh_context(&self, session_id: &str) {
        self.runtime
            .session_actors
            .refresh_context(session_id)
            .await;
    }

    /// Each watched session's revision state for `caller`; ids with no row are omitted.
    pub async fn revs(&self, ids: &[String], caller: Option<&str>) -> Result<Vec<SessionRev>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            // The row decides existence: an actor can outlive a deleted session.
            let (db, sid) = (self.runtime.db.clone(), id.clone());
            let Some((rev, reset_rev, working)) =
                blocking(move || db.session_rev_state(&sid)).await?
            else {
                continue;
            };
            let live = self
                .runtime
                .session_actors
                .rev_state(id, caller.map(str::to_string))
                .await;
            let (rev, reset_rev, working, in_flight) = match live {
                Some(s) => (s.rev, s.reset_rev, s.working, s.in_flight),
                None => (rev, reset_rev, working, 0),
            };
            out.push(SessionRev {
                session_id: id.clone(),
                rev,
                reset_rev,
                working,
                in_flight,
                viewers: Vec::new(),
            });
        }
        Ok(out)
    }

    pub async fn begin_resume(&self, session_id: &str) -> (ResumeWaitGuard, StopWatch) {
        self.runtime.session_registry.begin_resume(session_id).await
    }

    pub async fn wait_for_stopping_exit(
        &self,
        session_id: &str,
        stop: &mut StopWatch,
    ) -> Result<()> {
        let LiveState::Stopping { driver, mut exited } =
            self.runtime.session_registry.live_state(session_id).await
        else {
            if stop.was_stopped() {
                return Err(CoreError::SessionStopped {
                    session_id: session_id.to_string(),
                });
            }
            return Ok(());
        };
        let process = driver.pid().map(|pid| (pid, Identity::of(pid)));
        match await_exit_or_stop(&mut exited, EXIT_WAIT, Some(stop)).await {
            ExitWait::Exited => {
                self.runtime
                    .session_actors
                    .settle_arrivals(session_id)
                    .await?;
                if stop.was_stopped() {
                    return Err(CoreError::SessionStopped {
                        session_id: session_id.to_string(),
                    });
                }
                return Ok(());
            }
            ExitWait::Stopped => {
                return Err(CoreError::SessionStopped {
                    session_id: session_id.to_string(),
                });
            }
            ExitWait::TimedOut => {
                tracing::warn!(
                    "session {session_id}: the stopping harness had not exited after 10s"
                );
            }
        }
        if let Some((pid, process)) = process {
            orphan::force_kill_group(pid, process);
        }
        match await_exit_or_stop(&mut exited, EXIT_WAIT, Some(stop)).await {
            ExitWait::Exited => {
                self.runtime
                    .session_actors
                    .settle_arrivals(session_id)
                    .await?;
                if stop.was_stopped() {
                    return Err(CoreError::SessionStopped {
                        session_id: session_id.to_string(),
                    });
                }
                Ok(())
            }
            ExitWait::Stopped => Err(CoreError::SessionStopped {
                session_id: session_id.to_string(),
            }),
            ExitWait::TimedOut => {
                tracing::warn!(
                    "session {session_id}: the stopping harness outlived force-kill after 10s"
                );
                Err(CoreError::HarnessStillRunning {
                    binary: self.require_row(session_id).await?.harness.as_str().into(),
                })
            }
        }
    }

    pub async fn kill_and_await_exit(&self, session_id: &str) -> Result<()> {
        self.kill_and_await_exit_inner(session_id, None).await
    }

    pub async fn kill_and_await_exit_or_stop(
        &self,
        session_id: &str,
        stop: &mut StopWatch,
    ) -> Result<()> {
        self.kill_and_await_exit_inner(session_id, Some(stop)).await
    }

    async fn kill_and_await_exit_inner(
        &self,
        session_id: &str,
        stop: Option<&mut StopWatch>,
    ) -> Result<()> {
        if stop.as_ref().is_some_and(|s| s.was_stopped()) {
            return Err(CoreError::SessionStopped {
                session_id: session_id.to_string(),
            });
        }
        let Some((driver, exited)) = self
            .runtime
            .session_registry
            .mark_stopping_any(session_id, false)
            .await
        else {
            return Ok(());
        };
        tracing::info!("session {session_id}: stopping its harness to relaunch it");
        self.end_harness_inner(session_id, &driver, exited, stop)
            .await
    }

    pub(crate) async fn kill_and_see_out(&self, session_id: &str) -> Result<()> {
        let Some((driver, mut exited)) = self.runtime.session_registry.any_driver(session_id).await
        else {
            return Ok(());
        };
        let process = driver.pid().map(|pid| (pid, Identity::of(pid)));
        self.kill(session_id).await?;
        if await_exit_or_stop(&mut exited, EXIT_WAIT, None).await != ExitWait::Exited
            && let Some((pid, process)) = process
        {
            orphan::force_kill_group(pid, process);
            let _ = await_exit_or_stop(&mut exited, EXIT_WAIT, None).await;
        }
        Ok(())
    }

    async fn end_harness(
        &self,
        session_id: &str,
        driver: &Arc<dyn AgentDriver>,
        exited: watch::Receiver<bool>,
    ) -> bool {
        self.end_harness_inner(session_id, driver, exited, None)
            .await
            .is_ok()
    }

    async fn end_harness_inner(
        &self,
        session_id: &str,
        driver: &Arc<dyn AgentDriver>,
        mut exited: watch::Receiver<bool>,
        mut stop: Option<&mut StopWatch>,
    ) -> Result<()> {
        let process = driver.pid().map(|pid| (pid, Identity::of(pid)));
        driver.kill_detached();
        match await_exit_or_stop(&mut exited, EXIT_WAIT, stop.as_deref_mut()).await {
            ExitWait::Exited => return Ok(()),
            ExitWait::Stopped => {
                return Err(CoreError::SessionStopped {
                    session_id: session_id.to_string(),
                });
            }
            ExitWait::TimedOut => {}
        }
        tracing::warn!("session {session_id}: the harness had not exited after 10s");
        if let Some((pid, process)) = process {
            orphan::force_kill_group(pid, process);
        }
        match await_exit_or_stop(&mut exited, EXIT_WAIT, stop).await {
            ExitWait::Exited => Ok(()),
            ExitWait::Stopped => Err(CoreError::SessionStopped {
                session_id: session_id.to_string(),
            }),
            ExitWait::TimedOut => {
                tracing::warn!("session {session_id}: the harness had not exited after 10s");
                Err(CoreError::HarnessStillRunning {
                    binary: self.require_row(session_id).await?.harness.as_str().into(),
                })
            }
        }
    }

    /// Detached so the log stays clean; the actor then settles the row idle with an end time.
    pub(crate) async fn end_quietly_and_await_exit(&self, session_id: &str) {
        if let Some((driver, exited)) = self
            .runtime
            .session_registry
            .mark_stopping_any(session_id, true)
            .await
        {
            tracing::info!("session {session_id}: ending its harness");
            if let Err(e) = self
                .runtime
                .session_actors
                .settle_on_detach(session_id)
                .await
            {
                tracing::warn!("session {session_id}: its row keeps the harness's last state: {e}");
            }
            self.end_harness(session_id, &driver, exited).await;
            super::held::report_undelivered(
                self.runtime,
                session_id,
                false,
                "the session was ended before it read it",
            )
            .await;
        }
    }

    pub(crate) async fn await_exit(&self, session_id: &str, driver: &Arc<dyn AgentDriver>) -> bool {
        let Some((live, mut exited)) = self.runtime.session_registry.any_driver(session_id).await
        else {
            return true;
        };
        if !Arc::ptr_eq(&live, driver) {
            return true;
        }
        let done = await_exit_or_stop(&mut exited, EXIT_WAIT, None).await == ExitWait::Exited;
        if !done {
            tracing::warn!("session {session_id}: the harness had not exited after 10s");
        }
        done
    }

    /// For a relaunch no client asked for: open streams carry on to its `Relaunched` instead of ending on the exit.
    pub(crate) async fn kill_for_relaunch(&self, session_id: &str) {
        if self.runtime.session_registry.has_process(session_id).await
            && let Err(e) = self
                .runtime
                .session_actors
                .keep_streams_across_exit(session_id)
                .await
        {
            tracing::warn!("session {session_id}: its streams end with the relaunch: {e}");
        }
        // A harness still running relaunches nothing, so its exit must end the streams.
        if self.kill_and_await_exit(session_id).await.is_err() {
            self.end_kept_streams(session_id).await;
        }
    }

    /// Ends the streams `kill_for_relaunch` kept open when no relaunch followed.
    pub(crate) async fn end_kept_streams(&self, session_id: &str) {
        if let Err(e) = self
            .runtime
            .session_actors
            .end_kept_streams(session_id)
            .await
        {
            tracing::warn!("session {session_id}: could not end its kept streams: {e}");
        }
    }

    /// Relaunches the harness a goal capped, without the cap, once no turn runs: the cap is sticky and would refuse the user's next message.
    pub(crate) async fn lift_budget_cap(
        &self,
        session_id: &str,
        goal_id: &str,
        owned: &Weak<dyn AgentDriver>,
    ) {
        loop {
            let op = self.op_lock(session_id).await;
            let guard = op.lock().await;
            if !self.cap_still_owned(session_id, goal_id, owned).await {
                return;
            }
            if is_idle(&self.runtime.session_actors, session_id).await {
                if let Err(e) = self.relaunch_in_place(session_id, true, &guard).await {
                    self.end_kept_streams(session_id).await;
                    tracing::warn!(
                        "session {session_id}: the relaunch without its budget cap failed: {e}"
                    );
                }
                return;
            }
            drop(guard);
            tokio::time::sleep(LIFT_RETRY).await;
        }
    }

    /// False once another goal runs the session (its runner handles the cap), this one ended with the session or its workstream, or the capped harness is gone.
    async fn cap_still_owned(
        &self,
        session_id: &str,
        goal_id: &str,
        owned: &Weak<dyn AgentDriver>,
    ) -> bool {
        let (db, sid, gid) = (
            self.runtime.db.clone(),
            session_id.to_string(),
            goal_id.to_string(),
        );
        let read = blocking(move || Ok((db.live_goal_for_session(&sid)?, db.goal(&gid)?))).await;
        let (live, own) = match read {
            Ok(goals) => goals,
            Err(e) => {
                tracing::warn!("session {session_id}: its budget cap stays: {e}");
                return false;
            }
        };
        if live.is_some_and(|row| row.goal.id != goal_id) {
            return false;
        }
        let kept_down = own.is_some_and(|row| {
            matches!(
                row.goal.end_reason,
                Some(GoalEndReason::SessionEnded | GoalEndReason::WorkstreamArchived)
            )
        });
        if kept_down {
            return false;
        }
        match (owned.upgrade(), self.live_driver(session_id).await) {
            (Some(owned), Some(live)) => Arc::ptr_eq(&owned, &live),
            _ => false,
        }
    }

    /// On an error the caller ends the streams the kill kept open.
    async fn relaunch_in_place(
        &self,
        session_id: &str,
        boundary_on_relaunch: bool,
        held: &OpGuard<'_>,
    ) -> Result<()> {
        let session = self.require_row(session_id).await?;
        let project_path = self
            .runtime
            .workstreams()
            .find(&session.workstream_id)
            .await?
            .project_path;
        // A mode the user switched to live survives the relaunch.
        let permission_mode = self.permission_mode(session_id).await;
        let (_wait, mut stop) = self.begin_resume(session_id).await;
        if self.runtime.session_registry.has_process(session_id).await
            && let Err(e) = self
                .runtime
                .session_actors
                .keep_streams_across_exit(session_id)
                .await
        {
            tracing::warn!("session {session_id}: its streams end with the relaunch: {e}");
        }
        if let Err(e) = self
            .kill_and_await_exit_or_stop(session_id, &mut stop)
            .await
        {
            self.end_kept_streams(session_id).await;
            return Err(e);
        }
        let params = LaunchSessionParams {
            session,
            project_path,
            model: None,
            effort: None,
            permission_mode,
            resume: true,
            boundary_on_relaunch,
            max_budget_usd: None,
            extra_allowed_tools: Vec::new(),
            extra_disallowed_tools: Vec::new(),
            report_only: false,
        };
        let _ = held;
        let params = self.on_current_row(params).await?;
        let _ = self.require_chat_agent_snapshot(&params.session).await?;
        self.launch_driver_checked(params, Some(stop.seq()))
            .await
            .map(drop)
    }

    pub(crate) async fn thoughts_add_dirs(&self, project_path: &str) -> Result<Vec<PathBuf>> {
        let loaded = self.runtime.config.load().await?;
        let thoughts = loaded
            .config
            .thoughts
            .as_ref()
            .ok_or(CoreError::ThoughtsNotConfigured)?;
        let effective = thoughts.effective_config_for(project_path);
        Ok(effective
            .backend
            .thoughts_root(&self.runtime.environment.home_dir)
            .into_iter()
            .collect())
    }

    async fn memory_instructions(&self, workstream_id: &str) -> Option<String> {
        let listing = self
            .runtime
            .workstreams()
            .project_memory(workstream_id)
            .await
            .ok()?;
        if listing.key_check == memory::MemoryKeyCheck::Mismatch {
            return None;
        }
        let dir = PathBuf::from(listing.dir);
        let codex_config = self.runtime.paths.codex_home.join("config.toml");
        blocking(move || {
            // A thread's developerInstructions replaces a configured
            // developer_instructions rather than merging (observed on codex
            // 0.154.0), so a user who keeps their own gets no memory instead
            // of silently losing their rules.
            let user_has_own = std::fs::read_to_string(&codex_config)
                .is_ok_and(|text| config_sets_developer_instructions(&text));
            if user_has_own {
                return Ok(None);
            }
            Ok(memory::read_index(&dir).map(|index| memory::developer_instructions(&dir, &index)))
        })
        .await
        .ok()
        .flatten()
    }

    async fn lead_memory_index(&self, project_path: &str) -> Option<String> {
        let paths = &self.runtime.paths;
        let managed = paths.claude_managed_settings_files.clone();
        let config = paths.claude_config_dir.clone();
        let home = self.runtime.environment.home_dir.clone();
        let project = PathBuf::from(project_path);
        blocking(move || {
            let (dir, _) = memory::resolve(&managed, &config, &home, &project, None);
            Ok(memory::read_index(&dir))
        })
        .await
        .ok()
        .flatten()
    }

    async fn codex_lead_instructions(&self, prompt: &str, project_path: &str) -> String {
        let memory = self
            .lead_memory_index(project_path)
            .await
            .map_or_else(String::new, |index| {
                format!("\n## Project memory\n\nThe index of what is saved:\n\n{index}\n")
            });
        format!("{prompt}\n{}{memory}", lead::CODEX_NOTES)
    }

    async fn antigravity_lead_instructions(&self, prompt: &str, project_path: &str) -> String {
        let memory = self
            .lead_memory_index(project_path)
            .await
            .map_or_else(String::new, |index| {
                format!("\n## Project memory\n\nThe index of what is saved:\n\n{index}\n")
            });
        format!("{prompt}\n{}{memory}", lead::ANTIGRAVITY_NOTES)
    }

    async fn require_lead_antigravity_version(&self) -> Result<()> {
        let status = self.runtime.binaries.status(BinaryKind::Antigravity).await;
        let version = status.version.as_deref().and_then(parse_semver);
        if !version.is_some_and(|v| v >= inject::ANTIGRAVITY_LEAD_MIN) {
            return Err(CoreError::LeadTooOld {
                harness: Harness::Antigravity,
                found: version.map(|v| v.map(|part| part.to_string()).join(".")),
                min: inject::ANTIGRAVITY_LEAD_MIN
                    .map(|part| part.to_string())
                    .join("."),
            });
        }
        Ok(())
    }

    pub(super) async fn require_lead_codex_version(&self) -> Result<()> {
        let refused = |detail: &str| CoreError::LeadCodexGuard {
            detail: detail.to_string(),
        };
        let status = self.runtime.binaries.status(BinaryKind::Codex).await;
        let [major, minor, patch] = inject::CODEX_LEAD_MIN;
        let floor = format!("{major}.{minor}.{patch}");
        match (status.path.as_deref(), status.version.as_deref()) {
            (None, _) => return Err(refused("codex is not installed")),
            (Some(_), None) => {
                return Err(CoreError::LeadTooOld {
                    harness: Harness::Codex,
                    found: None,
                    min: floor,
                });
            }
            (Some(_), Some(found)) => {
                let parsed = parse_semver(found);
                if parsed.is_none_or(|version| version < inject::CODEX_LEAD_MIN) {
                    return Err(CoreError::LeadTooOld {
                        harness: Harness::Codex,
                        found: parsed.map(|v| v.map(|part| part.to_string()).join(".")),
                        min: floor,
                    });
                }
            }
        }
        Ok(())
    }

    async fn codex_lead(
        &self,
        session: &Session,
        project_path: &str,
        endpoint: Option<&AgentControlEndpoint>,
        mode: PermissionMode,
    ) -> Result<CodexLead> {
        let refused = |detail: &str| CoreError::LeadCodexGuard {
            detail: detail.to_string(),
        };
        self.require_lead_codex_version().await?;
        let endpoint = endpoint.ok_or_else(|| refused("agent control is not available"))?;
        let control = self.runtime.agent_control();
        let scratch = control
            .write_scope_of(&session.id, project_path)
            .await?
            .scratch;
        let writable = control
            .codex_sandbox_roots(&session.id, project_path, mode)
            .await?;
        // An app-owned home: the user's exec-policy rules would run commands outside the sandbox,
        // and codex has no switch to ignore them. Only the sign-in is shared.
        let (home, own_auth) = self
            .prepare_isolated_codex_home(session, || {
                refused(
                    "the codex Lead needs file-based codex credentials (auth.json); sign in with file storage",
                )
            })
            .await?;
        let text = |path: &Path| path.to_string_lossy().into_owned();
        Ok(CodexLead {
            env: vec![
                ("CODEX_HOME".into(), text(&home)),
                (lead::LEAD_SCRATCH_ENV.into(), text(&scratch)),
                ("TMPDIR".into(), text(&scratch)),
            ],
            args: [
                format!(
                    "projects.{}.trust_level='untrusted'",
                    toml::Value::String(project_path.to_string())
                ),
                codex::FILE_SIGN_IN.to_string(),
            ]
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect(),
            sandbox: LeadSandbox {
                guard: inject::codex_lead_guard_command(&endpoint.ctl, project_path),
                writable,
            },
            own_auth,
        })
    }

    async fn prepare_isolated_codex_home(
        &self,
        session: &Session,
        missing_auth: impl FnOnce() -> CoreError,
    ) -> Result<(PathBuf, Option<CodexLeadAuth>)> {
        let protected_agent = (!session.lead).then(|| {
            session
                .agent_name
                .clone()
                .unwrap_or_else(|| "agent".to_string())
        });
        if let Some(agent_name) = protected_agent.as_deref() {
            let home = lead_dirs::codex_home(&self.runtime.paths.app_data_dir, &session.id);
            let user_auth = self.runtime.paths.codex_home.join("auth.json");
            let name = agent_name.to_string();
            blocking(move || {
                prepare_protected_codex_dir(&home, &user_auth).map_err(|e| {
                    CoreError::ChatAgentSandboxUnavailable {
                        name,
                        harness: Harness::Codex,
                        detail: format!("could not prepare the chat's Codex folder: {e}"),
                    }
                })
            })
            .await?;
        }
        let LeadCodexHome {
            path: home,
            own_sign_in,
        } = self.place_lead_codex_home(session).await?;
        let own_auth = if own_sign_in {
            if let Some(agent_name) = protected_agent.as_deref() {
                let home_for_clean = home.clone();
                let name = agent_name.to_string();
                blocking(move || {
                    sanitize_isolated_codex_home(&home_for_clean, true).map_err(|e| {
                        CoreError::ChatAgentSandboxUnavailable {
                            name,
                            harness: Harness::Codex,
                            detail: format!("could not sanitize the chat's Codex folder: {e}"),
                        }
                    })
                })
                .await?;
            }
            self.sync_lead_codex_config(&home).await?;
            self.require_lead_codex_sign_in(&home).await?;
            let started_at = SystemTime::now();
            let launch_seq = self.runtime.lead_codex_sign_in.next_seq();
            let auth_home = home.clone();
            let lead_dir = lead_dirs::codex_home(&self.runtime.paths.app_data_dir, &session.id);
            let auth_mtime = blocking(move || {
                record_last_launch(&lead_dir, started_at);
                Ok(auth_mtime(&auth_home))
            })
            .await?;
            Some(CodexLeadAuth {
                home: home.clone(),
                started_at,
                auth_mtime,
                launch_seq,
            })
        } else {
            let user_config = self.runtime.paths.codex_home.join("config.toml");
            let home_for_sync = home.clone();
            let agent_name = protected_agent.clone();
            blocking(move || {
                let run = || -> std::io::Result<()> {
                    if agent_name.is_some() {
                        sanitize_isolated_codex_home(&home_for_sync, false)?;
                    }
                    sync_codex_safe_config(&user_config, &home_for_sync)
                };
                run().map_err(|e| match agent_name {
                    Some(name) => CoreError::ChatAgentSandboxUnavailable {
                        name,
                        harness: Harness::Codex,
                        detail: format!("could not prepare the chat's Codex folder: {e}"),
                    },
                    None => CoreError::Io(e),
                })
            })
            .await?;
            if !home.join("auth.json").is_file() {
                return Err(missing_auth());
            }
            None
        };
        Ok((home, own_auth))
    }

    pub(super) async fn sync_lead_codex_config(&self, home: &Path) -> Result<()> {
        let user_config = self.runtime.paths.codex_home.join("config.toml");
        let home = home.to_path_buf();
        blocking(move || Ok(sync_codex_safe_config(&user_config, &home)?)).await
    }

    /// Review notes ride along only for Implement, and never over a user's own instructions.
    async fn codex_developer_instructions(&self, session: &Session) -> Option<String> {
        let memory = self.memory_instructions(&session.workstream_id).await;
        if session.stage != Stage::Implement {
            return memory;
        }
        let codex_config = self.runtime.paths.codex_home.join("config.toml");
        let user_has_own = blocking(move || {
            Ok(std::fs::read_to_string(&codex_config)
                .is_ok_and(|text| config_sets_developer_instructions(&text)))
        })
        .await
        .unwrap_or(true);
        if user_has_own {
            return memory;
        }
        let notes = pipeline::review_notes_instruction(&session.workstream_id);
        Some(match memory {
            Some(memory) => format!("{memory}\n\n{notes}"),
            None => notes,
        })
    }

    async fn prompt_vars_for(&self, ws: &Workstream, template: &str) -> pipeline::PromptVars {
        let want_changed = template.contains("{{changed_files}}");
        let want_diff = template.contains("{{diff}}");
        let want_last = template.contains("{{last_commit}}");
        let git_vars = if want_changed || want_diff || want_last {
            let worktree = ws.worktree_path.clone();
            tokio::task::spawn_blocking(move || {
                crate::gitops::prompt_git_vars(
                    Path::new(&worktree),
                    want_changed,
                    want_diff,
                    want_last,
                )
            })
            .await
            .unwrap_or_default()
        } else {
            Default::default()
        };
        pipeline::PromptVars {
            branch: ws.branch.clone(),
            base_branch: ws.base_branch.trim_prefix("origin/").to_string(),
            changed_files: git_vars.changed_files,
            diff: git_vars.diff,
            last_commit: git_vars.last_commit,
        }
    }

    async fn action_prompt_bodies(
        &self,
        stage: Stage,
        ws: &Workstream,
    ) -> pipeline::ActionPromptBodies {
        let key = match stage {
            Stage::Commit => "commit",
            Stage::Ship => "ship",
            _ => return Default::default(),
        };
        let prompts = self.runtime.settings.get().await.prompts;
        let Some(template) = prompts
            .builtin_bodies
            .get(key)
            .filter(|t| !t.trim().is_empty())
        else {
            return Default::default();
        };
        let vars = self.prompt_vars_for(ws, template).await;
        let body = pipeline::substitute_vars(template, &vars);
        match stage {
            Stage::Commit => pipeline::ActionPromptBodies {
                commit: Some(body),
                ship: None,
            },
            _ => pipeline::ActionPromptBodies {
                commit: None,
                ship: Some(body),
            },
        }
    }

    /// A PTY agent's first turn for an app action, with the side effects its native start has.
    pub(crate) async fn pty_first_prompt(
        &self,
        ws: &Workstream,
        harness: Option<Harness>,
        req: hyprlayer_models::PtyFirstPrompt,
        spawned_by: Option<&AgentCaller>,
    ) -> String {
        let bodies = self.action_prompt_bodies(req.stage, ws).await;
        let prompt = pipeline::pty_prompt(
            req.stage,
            &req.input,
            &ws.base_branch,
            &bodies,
            harness,
            &ws.id,
        );
        self.stage_start_effects(ws, req.stage, &req.attached_docs, &req.input)
            .await;
        if let Err(e) = self
            .runtime
            .workstreams()
            .record_stage(
                &ws.id,
                req.stage,
                spawned_by.and_then(AgentCaller::session_id),
            )
            .await
        {
            tracing::warn!("workstream {}: stage not recorded: {e}", ws.id);
        }
        pipeline::append_docs(prompt, &req.attached_docs)
    }

    /// What starting a stage does besides its prompt, for a native session and a PTY agent alike.
    async fn stage_start_effects(
        &self,
        ws: &Workstream,
        stage: Stage,
        attached_docs: &[String],
        input: &str,
    ) {
        if stage == Stage::Implement {
            let worktree = ws.worktree_path.clone();
            let excluded =
                blocking(move || Ok(sidecar::ensure_review_dir_excluded(Path::new(&worktree))?))
                    .await;
            if let Err(e) = excluded {
                tracing::warn!(
                    "workstream {}: could not exclude the review dir: {e}",
                    ws.id
                );
            }
        }
        // Any route into building a plan activates it, not only the Approve & build button.
        if matches!(stage, Stage::Implement | Stage::Validate) {
            doc_status::activate_plans(
                &self.runtime.config,
                &ws.worktree_path,
                attached_docs,
                input,
            )
            .await;
        }
    }

    pub async fn prepare_start(
        &self,
        mut request: StartStageSessionRequest,
    ) -> Result<StartedStageSession> {
        let mut lineage = SessionLineage::user();
        if let Some(parent) = request.parent_session_id.take() {
            let (db, workstream_id) = (self.runtime.db.clone(), request.workstream.id.clone());
            let lookup = parent.clone();
            let found = blocking(move || db.get_session(&lookup)).await?;
            // A stale or foreign link is dropped, never fatal: the session still starts.
            if found.is_some_and(|s| s.workstream_id == workstream_id) {
                lineage.parent_session_id = Some(parent);
            } else {
                tracing::warn!(
                    "workstream {}: ignored a link to session {parent}, which isn't in it",
                    request.workstream.id
                );
            }
        }
        self.prepare_start_with(request, lineage).await
    }

    pub async fn prepare_start_with(
        &self,
        request: StartStageSessionRequest,
        lineage: SessionLineage,
    ) -> Result<StartedStageSession> {
        let StartStageSessionRequest {
            workstream,
            stage,
            input,
            attached_docs,
            harness,
            model,
            effort,
            permission_mode,
            prompt_name,
            client_message_id,
            parent_session_id: _,
            agent_key,
            allow_network,
        } = request;

        plain_docs(&attached_docs)?;
        let agent_key = agent_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .filter(|_| !lineage.lead && lineage.origin != SessionOrigin::Goal);

        struct ResolvedStart {
            harness: Harness,
            model: Option<String>,
            effort: Option<String>,
            permission_mode: Option<PermissionMode>,
            permission_mode_origin: Option<PermissionModeOrigin>,
            agent_key: Option<String>,
            agent_name: Option<String>,
            agent_snapshot: Option<String>,
        }

        let resolved = match agent_key {
            Some(key) => {
                let settings = self.runtime.settings.get().await;
                let worktree_path = PathBuf::from(&workstream.worktree_path);
                let project_root = PathBuf::from(&workstream.project_path);
                let home_dir = self.runtime.environment.home_dir.clone();
                let store_root = self.agent_store_root();
                let need_git = {
                    let k = key.clone();
                    let wt = worktree_path.clone();
                    let pr = project_root.clone();
                    let home = home_dir.clone();
                    let store = store_root.clone();
                    blocking(move || {
                        Ok(needed_git_vars_for_chat_agent(
                            &k,
                            &wt,
                            &pr,
                            &home,
                            store.as_deref(),
                        ))
                    })
                    .await
                    .unwrap_or_default()
                };
                let git_vars = if need_git.any() {
                    let wt = worktree_path.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::gitops::prompt_git_vars(
                            &wt,
                            need_git.changed_files,
                            need_git.diff,
                            need_git.last_commit,
                        )
                    })
                    .await
                    .unwrap_or_default()
                } else {
                    Default::default()
                };
                let prompt_vars = pipeline::PromptVars {
                    branch: workstream.branch.clone(),
                    base_branch: workstream.base_branch.trim_prefix("origin/").to_string(),
                    changed_files: git_vars.changed_files,
                    diff: git_vars.diff,
                    last_commit: git_vars.last_commit,
                };
                let skill_home = self.runtime.skills().skill_home();
                let library = settings.agents.clone();
                let mut snapshot = {
                    let k = key.clone();
                    let wt = worktree_path;
                    let pr = project_root;
                    let home = home_dir;
                    let store = store_root;
                    blocking(move || {
                        resolve_chat_agent(&ChatAgentResolveInput {
                            agent_key: &k,
                            worktree: &wt,
                            project_root: &pr,
                            home: &home,
                            skill_home: &skill_home,
                            store_root: store.as_deref(),
                            library: &library,
                            prompt_vars: &prompt_vars,
                            allow_network,
                        })
                    })
                    .await?
                };

                let resolved_harness = harness
                    .or(snapshot.harness)
                    .or_else(|| {
                        settings
                            .providers
                            .default_harness
                            .as_deref()
                            .map(Harness::parse)
                    })
                    .unwrap_or_default();
                let (resolved_mode, mode_origin) = match permission_mode {
                    Some(person_mode) => (Some(person_mode), Some(PermissionModeOrigin::Person)),
                    None => match snapshot.permission_mode_for(resolved_harness) {
                        Some(agent_mode) => {
                            if agent_mode == PermissionMode::BypassPermissions {
                                self.require_agent_bypass_worktree(
                                    &snapshot.name,
                                    Path::new(&workstream.worktree_path),
                                )
                                .await?;
                            }
                            (Some(agent_mode), Some(PermissionModeOrigin::Agent))
                        }
                        None => (None, None),
                    },
                };
                let effective_mode =
                    resolved_mode.unwrap_or_else(|| pipeline::policy_for(stage).permission_mode);
                check_provider_protections_for_mode(
                    &snapshot.name,
                    &snapshot.protection_policy(),
                    resolved_harness,
                    Some(effective_mode),
                    std::env::consts::OS,
                )?;
                let explicit_default = is_explicit_default_model(model.as_deref());
                snapshot.use_default_model = explicit_default;
                let resolved_model = if explicit_default {
                    None
                } else {
                    model
                        .filter(|m| !m.trim().is_empty())
                        .or_else(|| snapshot.model_for(resolved_harness))
                        .or_else(|| provider_default_model(&settings.providers, resolved_harness))
                };
                let resolved_effort = effort
                    .filter(|e| !e.trim().is_empty())
                    .or_else(|| snapshot.effort_for(resolved_harness, resolved_model.as_deref()))
                    .or_else(|| {
                        provider_default_effort(
                            &settings.providers,
                            resolved_harness,
                            resolved_model.as_deref(),
                        )
                    });
                let snapshot_json = serde_json::to_string(&snapshot)
                    .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
                ResolvedStart {
                    harness: resolved_harness,
                    model: resolved_model,
                    effort: resolved_effort,
                    permission_mode: resolved_mode,
                    permission_mode_origin: mode_origin,
                    agent_key: Some(snapshot.key),
                    agent_name: Some(snapshot.name),
                    agent_snapshot: Some(snapshot_json),
                }
            }
            None => ResolvedStart {
                harness: harness.unwrap_or_default(),
                model,
                effort,
                permission_mode,
                permission_mode_origin: None,
                agent_key: None,
                agent_name: None,
                agent_snapshot: None,
            },
        };
        let ResolvedStart {
            harness,
            model,
            effort,
            permission_mode,
            permission_mode_origin,
            agent_key: resolved_agent_key,
            agent_name: resolved_agent_name,
            agent_snapshot: agent_snapshot_json,
        } = resolved;
        let first_input = Some(input.trim().to_string()).filter(|t| !t.is_empty());
        let bodies = self.action_prompt_bodies(stage, &workstream).await;
        let prompt = pipeline::stage_prompt(
            harness,
            stage,
            &input,
            &workstream.base_branch,
            &bodies,
            &workstream.id,
        );
        self.stage_start_effects(&workstream, stage, &attached_docs, &input)
            .await;
        let wire_prompt = pipeline::append_docs(prompt.clone(), &attached_docs);
        let client_message_id =
            client_message_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let first_turn = FirstTurnRecord {
            text: wire_prompt.clone(),
            prompt_name: prompt_name.clone(),
            client_message_id: client_message_id.clone(),
            attachments: attached_docs.clone(),
        };
        let requested = (model.clone(), effort.clone());

        let parent_terminal = lineage.parent_terminal.clone();
        let (session, handoff) = {
            let new = NewSession {
                id: uuid::Uuid::new_v4().to_string(),
                workstream_id: workstream.id.clone(),
                stage,
                harness,
                cwd: workstream.worktree_path.clone(),
                first_input,
            };
            let db = self.runtime.db.clone();
            let _changing = self.changing_clearance(lineage.lead).await;
            blocking(move || {
                // A retry of a start that never launched runs what was asked for, not the harness default.
                db.insert_started_session(
                    new,
                    SessionStart {
                        model: requested.0.as_deref(),
                        effort: requested.1.as_deref(),
                        permission_mode,
                        permission_mode_origin,
                        agent_key: resolved_agent_key.as_deref(),
                        agent_name: resolved_agent_name.as_deref(),
                        agent_snapshot: agent_snapshot_json.as_deref(),
                        allow_network: resolved_agent_key.is_some() && allow_network,
                        first_turn: &first_turn,
                        origin: lineage.origin,
                        parent_session_id: lineage.parent_session_id.as_deref(),
                        lead: lineage.lead,
                        takes_over: lineage.takes_over.as_deref(),
                    },
                )
            })
            .await?
        };
        self.runtime.session_actors.sent_docs.record(
            &session.id,
            Some(&client_message_id),
            &wire_prompt,
            &attached_docs,
        );
        // Before the launch: its identity's depth is read from the link.
        if let Some((terminal_id, depth)) = parent_terminal {
            self.runtime.agent_links.link(
                &session.id,
                AgentCaller::Terminal { terminal_id },
                depth,
            );
        }
        self.runtime.session_titler.enqueue(&session.id, true);
        if let Err(e) = self
            .runtime
            .workstreams()
            .record_stage(&workstream.id, stage, session.spawn_parent())
            .await
        {
            tracing::warn!("workstream {}: stage not recorded: {e}", workstream.id);
        }

        Ok(StartedStageSession {
            session: session.clone(),
            handoff,
            prompt,
            launch: LaunchAndConverseParams {
                session,
                project_path: workstream.project_path,
                wire_prompt,
                stage,
                prompt_name,
                client_message_id,
                attachments: attached_docs,
                model,
                effort,
                permission_mode,
                bodies,
                extra_allowed_tools: Vec::new(),
                extra_disallowed_tools: Vec::new(),
                report_only: false,
            },
        })
    }

    pub async fn launch_and_converse(
        &self,
        params: LaunchAndConverseParams,
        author: Option<ClientRef>,
    ) -> Result<()> {
        let (launch, first) = params.into_parts();
        let harness = launch.session.harness;
        let driver = match self.launch_driver(launch).await {
            Ok(driver) => driver,
            Err(e) => {
                self.record_failed_start(&first, &e.to_string()).await;
                return Err(e);
            }
        };
        let session_id = first.session_id.clone();
        let record = first.clone();
        let conversed = self
            .converse(&driver, first, author, false)
            .await
            .map_err(|e| match e {
                CoreError::SessionNotFound { .. } => start_crash_error(harness, 1),
                e => e,
            });
        if let Err(e) = &conversed {
            // A harness left without its first turn would sit idle under a failed row.
            self.kill_for_relaunch(&session_id).await;
            self.record_failed_start(&record, &failure_notice(e)).await;
        }
        conversed
    }

    /// Sends the first turn, then the follow-up its stage asks for once that turn ends.
    async fn converse(
        &self,
        driver: &Arc<dyn AgentDriver>,
        first: FirstTurn,
        author: Option<ClientRef>,
        replay: bool,
    ) -> Result<()> {
        let session_id = first.session_id.clone();
        let Some((mut rx, followup)) = self.send_first_turn(driver, first, &author, replay).await?
        else {
            return Ok(());
        };
        let actors = &self.runtime.session_actors;
        let turn =
            followup::await_followup(&session_id, driver.as_ref(), actors, &mut rx, followup).await;
        self.continue_first_turn(&session_id, turn, author).await;
        Ok(())
    }

    async fn continue_first_turn(
        &self,
        session_id: &str,
        turn: Option<FollowupTurn>,
        author: Option<ClientRef>,
    ) {
        let sent = match turn {
            Some(turn) => self.send_followup(session_id, turn, author).await,
            None => false,
        };
        notices::followup_settled(self.runtime, session_id, sent).await;
    }

    /// A prepared start whose client left before asking for the launch.
    pub async fn fail_unlaunched(&self, params: LaunchAndConverseParams, reason: &str) {
        let (launch, first) = params.into_parts();
        // A goal's or an agent's start is discarded when it fails, as `start_detached` and goals do.
        if launch.session.origin != SessionOrigin::User {
            self.discard_unlaunched(&launch.session).await;
            return;
        }
        self.record_failed_start(&first, reason).await;
    }

    /// Launches and sends the first turn before returning, so a waiter never sees the session idle before it; only the follow-up runs on.
    pub(crate) async fn start_detached(
        &self,
        params: LaunchAndConverseParams,
        author: Option<ClientRef>,
    ) -> Result<()> {
        let (launch, first) = params.into_parts();
        let session = launch.session.clone();
        let driver = match self.launch_driver(launch).await {
            Ok(driver) => driver,
            Err(e) => {
                self.discard_unlaunched(&session).await;
                return Err(e);
            }
        };
        let Some((mut rx, followup)) = self.send_first_turn(&driver, first, &author, false).await?
        else {
            return Ok(());
        };
        let runtime = self.runtime.handle.clone();
        let actors = self.runtime.session_actors.clone();
        tokio::spawn(async move {
            let turn =
                followup::await_followup(&session.id, driver.as_ref(), &actors, &mut rx, followup)
                    .await;
            if let Some(runtime) = runtime.upgrade() {
                runtime
                    .sessions()
                    .continue_first_turn(&session.id, turn, author)
                    .await;
            }
        });
        Ok(())
    }

    /// The follow-up's receiver is subscribed before the send, so the first turn's end is never missed.
    async fn send_first_turn(
        &self,
        driver: &Arc<dyn AgentDriver>,
        first: FirstTurn,
        author: &Option<ClientRef>,
        replay: bool,
    ) -> Result<Option<(broadcast::Receiver<SessionEvent>, Followup)>> {
        let FirstTurn {
            session_id,
            wire_prompt,
            stage,
            prompt_name,
            client_message_id,
            attachments,
            followup,
        } = first;
        let op_lock = self.op_lock(&session_id).await;
        let turns = followup.as_ref().map(|_| driver.subscribe());
        let first_send = {
            let _guard = op_lock.lock().await;
            let ctx = SendContext {
                author: author.clone(),
                ..SendContext::default()
            };
            let nonce = self
                .reserve_turn(&session_id, Some(&client_message_id), &ctx, replay)
                .await?;
            if followup.is_some() {
                self.runtime.child_notices.owe_followup(&session_id);
            }
            if matches!(followup, Some(Followup::CodexExecute(_))) {
                driver.set_collab_mode(Some(CollabMode::Plan));
            }
            self.runtime.session_actors.sent_docs.record(
                &session_id,
                Some(&client_message_id),
                &wire_prompt,
                &attachments,
            );
            driver.send_user_turn(
                &wire_prompt,
                stage.map(Stage::as_str),
                prompt_name.as_deref(),
                nonce.as_deref().or(Some(&client_message_id)),
            )
        };
        if let Err(e) = first_send {
            notices::followup_settled(self.runtime, &session_id, false).await;
            return Err(e);
        }
        Ok(turns.zip(followup))
    }

    /// No harness ran to echo the prompt or report the exit, so both are stored here.
    async fn record_failed_start(&self, first: &FirstTurn, reason: &str) {
        let prompt = SessionEvent::UserMessage {
            text: first.wire_prompt.clone(),
            stage: first.stage.map(|stage| stage.as_str().to_string()),
            prompt_name: first.prompt_name.clone(),
            client_message_id: Some(first.client_message_id.clone()),
            author: None,
            attachments: first.attachments.clone(),
        };
        let ingress = self.runtime.session_actors.ingress(&first.session_id).await;
        let mut sent = ingress.send(prompt.clone()).await.is_ok();
        self.runtime.session_actors.sent_docs.take(
            &first.session_id,
            Some(&first.client_message_id),
            &first.wire_prompt,
        );
        if sent {
            sent = ingress.send(failed_start(reason)).await.is_ok();
        }
        if sent {
            return;
        }
        // No actor to store it: the row and log still have to say the start failed.
        let (db, id, reason) = (
            self.runtime.db.clone(),
            first.session_id.clone(),
            reason.to_string(),
        );
        if let Err(e) = blocking(move || db.append_failed_start(&id, Some(prompt), &reason)).await {
            tracing::warn!(
                "session {}: its failed start was not recorded: {e}",
                first.session_id
            );
        }
    }

    async fn record_failed_exit(&self, session_id: &str, reason: &str) {
        let ingress = self.runtime.session_actors.ingress(session_id).await;
        if ingress.send(failed_start(reason)).await.is_ok() {
            return;
        }
        let (db, id, why) = (
            self.runtime.db.clone(),
            session_id.to_string(),
            reason.to_string(),
        );
        if let Err(e) = blocking(move || db.append_failed_start(&id, None, &why)).await {
            tracing::warn!("session {session_id}: its failed retry was not recorded: {e}");
        }
    }

    async fn send_followup(
        &self,
        session_id: &str,
        turn: FollowupTurn,
        author: Option<ClientRef>,
    ) -> bool {
        let sent = self
            .send_app_turn(
                session_id,
                AppTurn {
                    text: turn.prompt,
                    prompt_name: None,
                    author,
                    nonce: uuid::Uuid::new_v4().to_string(),
                    collab_mode: turn.collab_mode,
                },
            )
            .await;
        if let Err(e) = &sent {
            tracing::warn!("session {session_id}: the follow-up was not sent: {e}");
        }
        sent.is_ok()
    }

    /// A client's relaunch; only it records the mode asked for, so a server-started one never rewrites it.
    pub async fn launch(&self, params: LaunchSessionParams) -> Result<Arc<dyn AgentDriver>> {
        self.launch_checked(params, None).await
    }

    pub async fn launch_checked(
        &self,
        params: LaunchSessionParams,
        expected_stop: Option<u64>,
    ) -> Result<Arc<dyn AgentDriver>> {
        let mut params = self.on_current_row(params).await?;
        let unsent = if params.resume && params.session.provider_session_id.is_none() {
            self.unsent_first_turn(&params.session).await
        } else {
            None
        };
        let session = params.session.clone();
        let session_id = session.id.clone();
        let (requested, requested_origin) = if session.agent_key.is_none() {
            (params.permission_mode, None)
        } else if params.permission_mode != session.requested_permission_mode {
            (params.permission_mode, Some(PermissionModeOrigin::Person))
        } else {
            (
                session.requested_permission_mode,
                session.permission_mode_origin,
            )
        };
        if requested_origin == Some(PermissionModeOrigin::Agent)
            && requested == Some(PermissionMode::BypassPermissions)
        {
            self.require_agent_bypass_worktree(
                session.agent_name.as_deref().unwrap_or("agent"),
                Path::new(&session.cwd),
            )
            .await?;
        }
        let mut snapshot = self.require_chat_agent_snapshot(&session).await?;
        let mut updated_snapshot = None;
        let mut clear_stored_model = false;
        if let Some(snap) = snapshot.as_mut() {
            if is_explicit_default_model(params.model.as_deref()) {
                params.model = None;
                clear_stored_model = true;
                if !snap.use_default_model {
                    snap.use_default_model = true;
                    updated_snapshot = Some(
                        serde_json::to_string(snap)
                            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?,
                    );
                }
            } else if params.model.is_some() && snap.use_default_model {
                snap.use_default_model = false;
                updated_snapshot = Some(
                    serde_json::to_string(snap)
                        .map_err(|e| CoreError::Io(std::io::Error::other(e)))?,
                );
            }
        }
        if updated_snapshot.is_some() || clear_stored_model {
            let (db, sid) = (self.runtime.db.clone(), session_id.clone());
            blocking(move || {
                if let Some(raw) = updated_snapshot.as_deref() {
                    db.set_session_agent_snapshot(&sid, raw)?;
                }
                if clear_stored_model {
                    db.set_session_model(&sid, None)?;
                }
                Ok(())
            })
            .await?;
        }
        params.permission_mode = requested;
        let launched = match self.end_leftover(&session).await {
            Ok(()) => {
                let had_read = unsent.is_some() && self.leftover(&session).await == Leftover::Read;
                self.launch_driver_checked(params, expected_stop)
                    .await
                    .map(|driver| (driver, had_read))
            }
            Err(e) => Err(e),
        };
        let (driver, had_read) = match launched {
            Ok(launched) => launched,
            Err(e) => {
                if unsent.is_some()
                    && !matches!(
                        e,
                        CoreError::HarnessCrashedAtStart { .. } | CoreError::SessionStopped { .. }
                    )
                {
                    self.record_failed_exit(&session_id, &e.to_string()).await;
                }
                return Err(e);
            }
        };
        let (db, sid) = (self.runtime.db.clone(), session_id.clone());
        if let Err(e) = blocking(move || {
            db.set_session_requested_permission_mode(&sid, requested, requested_origin)
        })
        .await
        {
            tracing::warn!("session {session_id}: could not record its mode: {e}");
        }
        let first = match had_read {
            true => self.carry_on(unsent).await,
            false => unsent.map(|first| (first, true)),
        };
        if let Some((first, replay)) = first {
            // Callers hold the op lock across the launch, and the first send takes it.
            let runtime = self.runtime.handle.clone();
            let driver = driver.clone();
            tokio::spawn(async move {
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                let session_id = first.session_id.clone();
                let replayed = runtime
                    .sessions()
                    .converse(&driver, first, None, replay)
                    .await;
                if let Err(e) = replayed {
                    tracing::warn!(
                        "session {session_id}: its unsent first turn was not replayed: {e}"
                    );
                }
            });
        }
        Ok(driver)
    }

    // WHY: the launch before this one can have moved the chat to another conversation since the caller
    // read the row, and what it said last can still be on its way to the log.
    async fn on_current_row(&self, params: LaunchSessionParams) -> Result<LaunchSessionParams> {
        if !params.resume {
            return Ok(params);
        }
        let id = &params.session.id;
        self.runtime.session_actors.settle_arrivals(id).await?;
        self.finish_asked_rewind(id).await?;
        Ok(LaunchSessionParams {
            session: self.require_row(id).await?,
            ..params
        })
    }

    async fn asked_rewind(&self, session_id: &str) -> Result<Option<AskedRewind>> {
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        blocking(move || db.asked_rewind(&id)).await
    }

    // WHY: its cut takes every later row, so no turn may be written while one is stored.
    async fn finish_asked_rewind(&self, session_id: &str) -> Result<()> {
        let Some(asked) = self.asked_rewind(session_id).await? else {
            return Ok(());
        };
        self.kill_and_await_exit(session_id).await?;
        let actors = &self.runtime.session_actors;
        actors
            .rewind(session_id, asked.cutoff, None, asked.waiting)
            .await
            .map(drop)
    }

    async fn end_uncut(&self, session_id: &str) {
        let settled = self.runtime.session_actors.settle_on_detach(session_id);
        if let Err(e) = settled.await {
            tracing::warn!("session {session_id}: its row keeps the harness's last state: {e}");
        }
        if let Err(e) = self.kill_and_await_exit(session_id).await {
            tracing::warn!("session {session_id}: its harness outlives a rewind left undone: {e}");
        }
    }

    async fn end_leftover(&self, session: &Session) -> Result<()> {
        let (db, id) = (self.runtime.db.clone(), session.id.clone());
        let left: Vec<_> = blocking(move || db.list_orphans())
            .await?
            .into_iter()
            .filter(|(_, of, _)| *of == id)
            .collect();
        match reap_orphans(&self.runtime.db, &left).await.running {
            running if running.is_empty() => Ok(()),
            _ => Err(CoreError::HarnessStillRunning {
                binary: session.harness.as_str().into(),
            }),
        }
    }

    async fn leftover(&self, session: &Session) -> Leftover {
        if session.harness != Harness::Claude || session.provider_session_id.is_some() {
            return Leftover::None;
        }
        let config = self.runtime.paths.claude_config_dir.clone();
        let (id, cwd) = (session.id.clone(), PathBuf::from(&session.cwd));
        tokio::task::spawn_blocking(move || claude_driver::leftover(&id, &config, &cwd))
            .await
            .unwrap_or(Leftover::None)
    }

    async fn carry_on(&self, read: Option<FirstTurn>) -> Option<(FirstTurn, bool)> {
        let first = read?;
        let (db, id) = (self.runtime.db.clone(), first.session_id.clone());
        let log = blocking(move || db.session_log(&id))
            .await
            .unwrap_or_default();
        let turn = FirstTurn {
            wire_prompt: stopped_mid_turn(Harness::Claude, &log),
            stage: None,
            prompt_name: Some(pipeline::RESTART_PROMPT_NAME.into()),
            client_message_id: uuid::Uuid::new_v4().to_string(),
            attachments: Vec::new(),
            ..first
        };
        Some((turn, false))
    }

    /// The first turn a start that failed before any init still owes its harness, follow-up included.
    async fn unsent_first_turn(&self, session: &Session) -> Option<FirstTurn> {
        let (db, id) = (self.runtime.db.clone(), session.id.clone());
        let (log, stored, input) = blocking(move || {
            Ok((
                db.session_log(&id)?,
                db.session_first_turn(&id)?,
                db.session_first_input(&id)?,
            ))
        })
        .await
        .ok()?;
        if !owes_first_turn(&log) {
            return None;
        }
        // The log's turn, not the one stored at start: a rewind may have replaced it.
        let turn = log
            .into_iter()
            .find_map(|e| match e.event {
                SessionEvent::UserMessage {
                    text,
                    prompt_name,
                    client_message_id,
                    attachments,
                    ..
                } => Some(FirstTurnRecord {
                    text,
                    prompt_name,
                    client_message_id: client_message_id
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    attachments,
                }),
                _ => None,
            })
            .or(stored.clone())?;
        let attachments = match turn.attachments {
            logged if !logged.is_empty() => logged,
            _ => stored
                .filter(|stored| stored.client_message_id == turn.client_message_id)
                .map(|stored| stored.attachments)
                .unwrap_or_default(),
        };
        let workstream = self
            .runtime
            .workstreams()
            .find(&session.workstream_id)
            .await
            .ok()?;
        let bodies = self.action_prompt_bodies(session.stage, &workstream).await;
        let wire_prompt = pipeline::recompose_first_turn(
            session.harness,
            session.stage,
            input.as_deref().unwrap_or_default(),
            &workstream.base_branch,
            &bodies,
            &workstream.id,
            &turn.text,
        );
        Some(FirstTurn {
            session_id: session.id.clone(),
            wire_prompt,
            stage: Some(session.stage),
            prompt_name: turn.prompt_name,
            client_message_id: turn.client_message_id,
            attachments,
            followup: followup::followup_for(session.harness, session.stage, &bodies),
        })
    }

    /// For a caller holding the op lock: launches only when no harness is live, as `ResumeSession` does; `None` means one was.
    pub(crate) async fn launch_if_exited_held(
        &self,
        params: LaunchSessionParams,
        _held: &OpGuard<'_>,
    ) -> Result<Option<Arc<dyn AgentDriver>>> {
        if self.is_live(&params.session.id).await {
            return Ok(None);
        }
        let (_wait, mut stop) = self.begin_resume(&params.session.id).await;
        self.wait_for_stopping_exit(&params.session.id, &mut stop)
            .await?;
        let params = self.on_current_row(params).await?;
        if params.session.agent_key.is_some()
            && params.permission_mode == Some(PermissionMode::BypassPermissions)
            && params.session.permission_mode_origin == Some(PermissionModeOrigin::Agent)
        {
            self.require_agent_bypass_worktree(
                params.session.agent_name.as_deref().unwrap_or("agent"),
                Path::new(&params.session.cwd),
            )
            .await?;
        }
        let _ = self.require_chat_agent_snapshot(&params.session).await?;
        self.launch_driver_checked(params, Some(stop.seq()))
            .await
            .map(Some)
    }

    pub(crate) async fn resume_if_exited_held(
        &self,
        session: Session,
        project_path: String,
        held: &OpGuard<'_>,
    ) -> Result<Option<Arc<dyn AgentDriver>>> {
        let params = LaunchSessionParams {
            permission_mode: session.requested_permission_mode,
            session,
            project_path,
            model: None,
            effort: None,
            resume: true,
            boundary_on_relaunch: true,
            max_budget_usd: None,
            extra_allowed_tools: Vec::new(),
            extra_disallowed_tools: Vec::new(),
            report_only: false,
        };
        self.launch_if_exited_held(params, held).await
    }

    pub(crate) async fn launch_driver(
        &self,
        params: LaunchSessionParams,
    ) -> Result<Arc<dyn AgentDriver>> {
        self.launch_driver_checked(params, None).await
    }

    async fn launch_driver_checked(
        &self,
        mut params: LaunchSessionParams,
        expected_stop: Option<u64>,
    ) -> Result<Arc<dyn AgentDriver>> {
        if let Some(expected) = expected_stop
            && self
                .runtime
                .session_registry
                .stop_seq(&params.session.id)
                .await
                != expected
        {
            return Err(CoreError::SessionStopped {
                session_id: params.session.id,
            });
        }
        let (workstream, _held) = self
            .runtime
            .workstreams()
            .hold_unarchived(&params.session.workstream_id)
            .await?;
        self.runtime
            .skills()
            .repair_links(Path::new(&workstream.worktree_path))
            .await;
        let chat_agent = self.require_chat_agent_snapshot(&params.session).await?;
        if let Some(snap) = chat_agent.as_ref() {
            let effective_mode = launch_policy(
                params.session.harness,
                params.session.stage,
                params.permission_mode,
            )
            .permission_mode();
            check_provider_protections_for_mode(
                &snap.name,
                &snap.protection_policy(),
                params.session.harness,
                Some(effective_mode),
                std::env::consts::OS,
            )?;
        }
        // A relaunch that names no model keeps the session's model and effort, not the harness defaults.
        if params.resume && params.model.is_none() {
            if !chat_agent.as_ref().is_some_and(|s| s.use_default_model) {
                params.model = params.session.model.clone();
            }
            if params.effort.is_none() {
                let (db, id) = (self.runtime.db.clone(), params.session.id.clone());
                params.effort = blocking(move || db.session_effort(&id)).await?;
            }
        }
        self.wait_out_start_crashes(&params.session).await?;
        self.end_leftover(&params.session).await?;
        let session = &params.session;
        let session_id = session.id.clone();
        let resume = params.resume;

        if resume {
            let db = self.runtime.db.clone();
            let id = session_id.clone();
            let _ = blocking(move || db.set_session_state(&id, SessionState::Running)).await;
        }

        let described = format!(
            "{:?} {:?} (model {}, effort {}, resume {resume})",
            session.harness,
            session.stage,
            params.model.as_deref().unwrap_or("default"),
            params.effort.as_deref().unwrap_or("default"),
        );
        let policy = launch_policy(session.harness, session.stage, params.permission_mode);
        // opencode's one shared server has no per-session identity to attach a token to.
        let identity = match session.harness {
            Harness::Opencode => None,
            Harness::Claude | Harness::Codex | Harness::Antigravity => {
                let control = self.runtime.agent_control();
                let (parent, depth) = control.session_lineage(session).await;
                control
                    .identity_env(AgentIdentity {
                        caller: AgentCaller::Session {
                            session_id: session_id.clone(),
                        },
                        workstream_id: session.workstream_id.clone(),
                        project_path: params.project_path.clone(),
                        depth,
                        parent,
                        launch_mode: Some(policy.permission_mode()),
                        report_only: params.report_only,
                        harness: Some(session.harness),
                        lead: session.lead,
                    })
                    .await
            }
        };
        let (identity_env, token) = identity.unzip();
        let lead_prompt = match session.lead {
            true => Some(self.lead_prompt(&params.project_path).await),
            false => None,
        };
        let spawned = self
            .spawn_driver(
                &params,
                &workstream,
                policy,
                identity_env.unwrap_or_default(),
                lead_prompt.as_deref(),
                chat_agent.as_ref(),
            )
            .await;
        let (driver, rx, launched_mode, own_codex_sign_in) = match spawned {
            Ok(spawned) => spawned,
            Err(e) => {
                tracing::error!("session {session_id}: {described} failed to start: {e}");
                // Resume marked the row running before the spawn; put it back.
                if resume {
                    let db = self.runtime.db.clone();
                    let id = session_id.clone();
                    let previous = session.state;
                    let _ = blocking(move || db.set_session_state(&id, previous)).await;
                }
                return Err(e);
            }
        };
        tracing::info!(
            "session {session_id} (workstream {}): {described} started as pid {:?} in {}, mode {launched_mode:?}",
            session.workstream_id,
            driver.pid(),
            session.cwd
        );

        // A running session's next restart wake comes from this launch's own rows, not a queued one.
        let (db, sid) = (self.runtime.db.clone(), session_id.clone());
        if let Err(e) = blocking(move || db.delete_pending_wake(&sid)).await {
            tracing::warn!("session {session_id}: its queued restart wake stays: {e}");
        }
        if let Some(pid) = driver.pid() {
            let db = self.runtime.db.clone();
            let sid = session_id.clone();
            if let Err(e) = blocking(move || db.record_orphan(pid as i64, &sid)).await {
                tracing::warn!("session {session_id}: could not record pid {pid}: {e}");
            }
        }

        // No harness reports its effort, so the row keeps the one it launched with.
        let (db, sid, effort) = (
            self.runtime.db.clone(),
            session_id.clone(),
            params.effort.clone(),
        );
        if let Err(e) = blocking(move || db.set_session_effort(&sid, effort.as_deref())).await {
            tracing::warn!("session {session_id}: could not record its effort: {e}");
        }

        if let Some(expected) = expected_stop
            && self.runtime.session_registry.stop_seq(&session_id).await != expected
        {
            driver.kill_detached();
            if resume {
                let db = self.runtime.db.clone();
                let id = session_id.clone();
                let previous = session.state;
                let _ = blocking(move || {
                    db.clear_orphans_for(&id)?;
                    db.set_session_state(&id, previous)
                })
                .await;
            }
            return Err(CoreError::SessionStopped { session_id });
        }

        let ingress = self.runtime.session_actors.ingress(&session_id).await;

        let has_history = if resume {
            let db = self.runtime.db.clone();
            let id = session_id.clone();
            blocking(move || db.next_session_seq(&id))
                .await
                .map(|seq| seq > 0)
                .unwrap_or(false)
        } else {
            false
        };

        let workflow = WorkflowChannel::new();
        let launch = match self
            .runtime
            .session_actors
            .launched(&session_id, &driver, workflow.clone())
            .await
        {
            Ok(launch) => launch,
            Err(e) => {
                driver.kill();
                return Err(e);
            }
        };

        // WHY: `Relaunched` must settle in the log before `session_registry.insert` exposes the
        // new driver to lockless `keep_for_relaunch` callers.
        if has_history {
            if params.boundary_on_relaunch {
                let quiet = !self.runtime.take_cut_off(&session_id);
                let relaunched = SessionEvent::Relaunched {
                    quiet,
                    reason: None,
                };
                let _ = ingress.send(relaunched).await;
            }
            workflow_bridge::recover_workflow_runs(&self.runtime.db, &session_id, &workflow).await;
        }
        if resume {
            self.stay_stopped(session, driver.as_ref()).await;
        } else if has_history {
            let _ = self
                .runtime
                .session_actors
                .settle_arrivals(&session_id)
                .await;
        }

        {
            let _changing = self.changing_clearance(session.lead).await;
            let inserted = self
                .runtime
                .session_registry
                .insert_if_unstopped(
                    session_id.clone(),
                    driver.clone(),
                    launched_mode,
                    expected_stop,
                )
                .await;
            if !inserted {
                driver.kill_detached();
                if resume {
                    let db = self.runtime.db.clone();
                    let id = session_id.clone();
                    let previous = session.state;
                    let _ = blocking(move || {
                        db.clear_orphans_for(&id)?;
                        db.set_session_state(&id, previous)
                    })
                    .await;
                }
                return Err(CoreError::SessionStopped { session_id });
            }
        }
        if let Some(prompt) = lead_prompt {
            // WHY: a live check greps `lead_prompt_hash` and compares it with the transcript's next request.
            let hash = format!("{:x}", Sha256::digest(prompt.as_bytes()));
            tracing::info!(
                "session {session_id}: Lead launched on {:?}, resume {resume}, lead_prompt_hash={}",
                session.harness,
                &hash[..12]
            );
            let launch = LeadLaunch {
                project_path: params.project_path.clone(),
                prompt,
                restart_asked: false,
            };
            self.runtime
                .session_registry
                .set_lead_launch(&session_id, launch)
                .await;
        }

        if session.lead {
            self.restore_remote_control(&session_id, &params.project_path);
        }

        spawn_relay(
            rx,
            ingress.of_launch(launch),
            self.runtime.handle.clone(),
            session_id.clone(),
            session.harness,
            Arc::downgrade(&driver),
            driver.tells_reads(),
            own_codex_sign_in,
            token,
        );
        if resume {
            super::held::resend(self.runtime, &session_id, &driver).await;
            let (db, id) = (self.runtime.db.clone(), session_id.clone());
            let _ = blocking(move || db.set_session_person_stopped(&id, false)).await;
        }

        Ok(driver)
    }

    // WHY: every client resends its queue on each exit, or a crashing harness relaunches forever.
    async fn wait_out_start_crashes(&self, session: &Session) -> Result<()> {
        let Some(crashes) = self
            .runtime
            .session_registry
            .start_crashes(&session.id)
            .await
        else {
            return Ok(());
        };
        if crashes.count >= START_CRASH_LIMIT {
            return Err(start_crash_error(session.harness, crashes.count));
        }
        let pause = START_CRASH_PAUSE * 2u32.pow(crashes.count - 1);
        tokio::time::sleep(pause.saturating_sub(crashes.last.elapsed())).await;
        Ok(())
    }

    pub async fn retry_start(&self, session_id: &str) {
        self.runtime
            .session_registry
            .forget_start_crashes(session_id)
            .await;
    }

    fn restore_remote_control(&self, session_id: &str, project_path: &str) {
        let runtime = self.runtime.handle.clone();
        let (session_id, project_path) = (session_id.to_string(), project_path.to_string());
        tokio::spawn(async move {
            let Some(runtime) = runtime.upgrade() else {
                return;
            };
            let lead = runtime.settings.get().await.agent_control.lead();
            if !lead.remote_control.contains(&project_path) {
                return;
            }
            let applied = runtime
                .sessions()
                .apply_remote_control(&session_id, &project_path, true)
                .await;
            if let Err(e) = applied {
                tracing::warn!("session {session_id}: Remote Control did not start: {e}");
            }
            let _ = runtime
                .events
                .send(RuntimeEvent::WorkstreamsChanged { project_path });
        });
    }

    pub(crate) async fn apply_remote_control(
        &self,
        session_id: &str,
        project_path: &str,
        enabled: bool,
    ) -> Result<()> {
        let Some(driver) = self.live_driver(session_id).await else {
            return Ok(());
        };
        let project = Path::new(project_path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| project_path.to_string());
        let url = driver
            .set_remote_control(enabled, &format!("{project} Lead"))
            .await?;
        self.runtime
            .set_remote_control_url(session_id, url.filter(|_| enabled));
        Ok(())
    }

    async fn spawn_driver(
        &self,
        params: &LaunchSessionParams,
        workstream: &Workstream,
        policy: LaunchPolicy,
        identity_env: Vec<(String, String)>,
        lead_prompt: Option<&str>,
        chat_agent: Option<&ChatAgentSnapshot>,
    ) -> Result<(
        Arc<dyn AgentDriver>,
        broadcast::Receiver<SessionEvent>,
        Option<PermissionMode>,
        Option<CodexLeadAuth>,
    )> {
        let LaunchSessionParams {
            session,
            project_path,
            resume,
            max_budget_usd,
            extra_allowed_tools,
            extra_disallowed_tools,
            report_only,
            ..
        } = params;
        let (model, effort, resume) = (params.model.clone(), params.effort.clone(), *resume);
        let rewinds = match resume {
            true => {
                let (db, sid) = (self.runtime.db.clone(), session.id.clone());
                blocking(move || db.session_rewinds(&sid)).await?
            }
            false => Rewinds::default(),
        };
        let owed_cut = (!rewinds.owed.is_empty()).then(|| OwedCut {
            held: rewinds.owed.clone(),
            kept: rewinds.kept.messages,
        });
        // WHY: with no message left there is nothing to go on from, and a new conversation holds none.
        let starts_over = owed_cut.as_ref().is_some_and(|cut| cut.kept == 0);
        let resumed_id = session
            .provider_session_id
            .clone()
            .filter(|_| resume && !starts_over);
        // Empty at `off`: no identity, so no MCP server either.
        let endpoint = self
            .runtime
            .agent_control_endpoint
            .as_ref()
            .filter(|_| !identity_env.is_empty());
        match session.harness {
            Harness::Opencode => {
                let LaunchPolicy::Opencode { permission_mode } = policy else {
                    unreachable!("opencode harness yields an opencode launch policy")
                };
                if model
                    .as_deref()
                    .is_some_and(|model| !opencode_model_is_supported(model))
                {
                    return Err(CoreError::OpencodeProviderUnsupported);
                }
                let server = self.runtime.providers().opencode_server().await?;
                if let Some(model) = model.as_deref()
                    && server.knows_model(model).await == Some(false)
                {
                    return Err(CoreError::OpencodeModelUnavailable {
                        model: model.to_string(),
                    });
                }
                if resume && !starts_over && resumed_id.is_none() {
                    tracing::warn!(
                        "opencode session {} has no recorded OpenCode session; starting a new one",
                        session.id
                    );
                }
                let session_opts = match chat_agent {
                    Some(snap) => {
                        let config_home = self
                            .runtime
                            .environment
                            .var("XDG_CONFIG_HOME")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| self.runtime.environment.home_dir.join(".config"));
                        let custom = self
                            .runtime
                            .environment
                            .var("OPENCODE_CONFIG")
                            .map(PathBuf::from);
                        let files = crate::opencode::permissions::config_files(
                            &config_home,
                            custom,
                            Path::new(&session.cwd),
                        );
                        let stage = session.stage;
                        let snap_for_mode = snap.clone();
                        let build_permissions = Arc::new(move |mode: PermissionMode| {
                            let mut permissions =
                                snap_for_mode.opencode_permissions(Some(mode), &files);
                            if stage == Stage::Validate {
                                permissions.push(serde_json::json!({
                                    "action": "edit",
                                    "resource": "*",
                                    "effect": "deny",
                                }));
                            }
                            permissions
                        });
                        OpenCodeSessionOpts {
                            effort: effort.as_deref().and_then(|e| {
                                normalize_effort(e, Harness::Opencode, model.as_deref())
                            }),
                            permissions: build_permissions(permission_mode),
                            update_permissions: true,
                            permissions_for_mode: Some(build_permissions),
                            system_prompt: snap.system_prompt_appendix(false),
                            agent_rules: snap.rules.clone(),
                            permission_mode: Some(permission_mode),
                        }
                    }
                    None => OpenCodeSessionOpts::default(),
                };
                let (driver, rx) = OpenCodeDriver::spawn(
                    server,
                    &session.cwd,
                    model,
                    resumed_id.as_deref(),
                    owed_cut.as_ref(),
                    session_opts,
                )
                .await
                .map_err(|detail| CoreError::Opencode { detail })?;
                let driver: Arc<dyn AgentDriver> = driver;
                Ok((driver, rx, None, None))
            }
            Harness::Codex => {
                let bin = self.runtime.binaries.require(BinaryKind::Codex).await?;
                let add_dirs = self.thoughts_add_dirs(project_path).await?;
                let LaunchPolicy::Codex {
                    permission_mode,
                    posture,
                } = policy
                else {
                    unreachable!("codex harness yields a codex launch policy")
                };

                let lead = match session.lead {
                    true => Some(
                        self.codex_lead(session, project_path, endpoint, permission_mode)
                            .await?,
                    ),
                    false => None,
                };
                let mut extra_args = Vec::new();
                if let Some(endpoint) = endpoint
                    && (session.lead || self.codex_supports_mcp().await)
                {
                    let read_only =
                        !session.lead && permission_mode != PermissionMode::BypassPermissions;
                    match inject::codex_mcp_args(&endpoint.ctl, &identity_env, read_only) {
                        Some(args) => extra_args = args,
                        None if session.lead => {
                            return Err(CoreError::LeadCodexGuard {
                                detail: "the agent-control tools could not be configured".into(),
                            });
                        }
                        None => tracing::info!(
                            "codex session {} gets no MCP server: a value cannot be a TOML literal",
                            session.id
                        ),
                    }
                }
                let mut env = self.runtime.child_env().await;
                env.extend(identity_env);
                if let Some(lead) = &lead {
                    env.extend(lead.env.clone());
                    extra_args.extend(lead.args.clone());
                }
                let chat_policy = chat_agent
                    .map(ChatAgentSnapshot::protection_policy)
                    .unwrap_or_default();
                let mut protected_own_auth = None;
                let agent_sandbox = if lead.is_none()
                    && !chat_policy.is_empty()
                    && let Some(snap) = chat_agent
                {
                    let (isolated_home, agent_own_auth) = self
                        .prepare_isolated_codex_home(session, || {
                            CoreError::ChatAgentSandboxUnavailable {
                                name: snap.name.clone(),
                                harness: Harness::Codex,
                                detail: "protected Codex chats need file-based codex credentials (auth.json); sign in with file storage".into(),
                            }
                        })
                        .await?;
                    protected_own_auth = agent_own_auth;
                    env.push((
                        "CODEX_HOME".into(),
                        isolated_home.to_string_lossy().into_owned(),
                    ));
                    let trust_key = |p: &str| {
                        inject::toml_literal(p)
                            .unwrap_or_else(|| toml::Value::String(p.to_string()).to_string())
                    };
                    extra_args.push("-c".into());
                    extra_args.push(format!(
                        "projects.{}.trust_level='untrusted'",
                        trust_key(&session.cwd)
                    ));
                    if *project_path != session.cwd {
                        extra_args.push("-c".into());
                        extra_args.push(format!(
                            "projects.{}.trust_level='untrusted'",
                            trust_key(project_path)
                        ));
                    }
                    extra_args.push("-c".into());
                    extra_args.push(codex::FILE_SIGN_IN.to_string());
                    let confined_paths = if chat_policy.confined {
                        Some(resolve_confined_paths(
                            Path::new(&session.cwd),
                            Path::new(project_path),
                            &add_dirs,
                            &self.runtime.environment.home_dir,
                            |k| {
                                self.runtime
                                    .environment
                                    .var(k)
                                    .map(|v| v.to_string_lossy().into_owned())
                            },
                            &snap.name,
                            Harness::Codex,
                        )?)
                    } else {
                        None
                    };
                    let (writable, readable, mut read_only_subpaths, mut deny_read) =
                        match &confined_paths {
                            Some(paths) => (
                                paths.sandbox_write_roots(),
                                paths.sandbox_read_roots(),
                                paths.git_read_only_paths(),
                                paths.secret_deny_read_paths(),
                            ),
                            None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
                        };
                    if chat_policy.confined {
                        deny_read.push(isolated_home);
                        deny_read.push(self.runtime.paths.codex_home.clone());
                        let default_codex = self.runtime.environment.home_dir.join(".codex");
                        if default_codex != self.runtime.paths.codex_home {
                            deny_read.push(default_codex);
                        }
                    } else {
                        read_only_subpaths.push(isolated_home);
                        read_only_subpaths.push(self.runtime.paths.codex_home.clone());
                    }
                    let (guard, launch_dir) = if !chat_policy.rules.is_empty() {
                        let ctl_endpoint = self
                            .runtime
                            .agent_control_endpoint
                            .as_ref()
                            .ok_or_else(|| CoreError::ChatAgentSandboxUnavailable {
                                name: snap.name.clone(),
                                harness: Harness::Codex,
                                detail: "the rule guard hook binary is unavailable".into(),
                            })?;
                        let dir = self.runtime.pty_agents.chat_launch_dir();
                        let guard_policy = crate::agent_helpers::HelperGuardPolicy {
                            helper_name: snap.name.clone(),
                            permission_mode: None,
                            parent_mode: permission_mode,
                            allowed_delegates: None,
                            allowed_skills: None,
                            safe_delegates: None,
                            deny_all: false,
                            rules: chat_policy.rules.clone(),
                            confined_write_roots: None,
                            confined_read_roots: None,
                            protected_write_paths: Vec::new(),
                            protected_read_paths: Vec::new(),
                            network_off: false,
                            strict_mcp: true,
                            harness: Some(Harness::Codex),
                        };
                        let policy_json = serde_json::to_string(&guard_policy)
                            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
                        let policy_path = write_private_launch_file(
                            &dir,
                            "codex-agent-guard.json",
                            policy_json.as_bytes(),
                        )?;
                        let cmd =
                            inject::codex_helper_guard_command(&ctl_endpoint.ctl, &policy_path);
                        if cfg!(windows) && inject::toml_literal(&cmd).is_none() {
                            return Err(CoreError::ChatAgentSandboxUnavailable {
                                name: snap.name.clone(),
                                harness: Harness::Codex,
                                detail: "the rule guard hook path could not be quoted for Codex on Windows".into(),
                            });
                        }
                        (Some(cmd), Some(dir))
                    } else {
                        (None, None)
                    };
                    Some(AgentSandbox {
                        agent_name: snap.name.clone(),
                        base_posture: posture,
                        worktree: PathBuf::from(&session.cwd),
                        add_dirs: add_dirs.clone(),
                        network_off: chat_policy.network_off,
                        confined: chat_policy.confined,
                        writable,
                        readable,
                        read_only_subpaths,
                        deny_read,
                        guard,
                        launch_dir,
                    })
                } else {
                    None
                };
                if chat_policy.network_off {
                    env.extend(
                        SANDBOX_CARGO_ENV
                            .into_iter()
                            .map(|(k, v)| (k.to_string(), v.to_string())),
                    );
                }
                let codex_mcp_servers = if lead.is_none() && chat_policy.is_empty() {
                    chat_agent.and_then(ChatAgentSnapshot::codex_mcp_servers)
                } else {
                    None
                };
                if lead.is_none()
                    && agent_sandbox.is_none()
                    && let Some(snap) = chat_agent
                    && snap.codex_disable_agents()
                {
                    extra_args.push("-c".into());
                    extra_args.push("agents.enabled=false".into());
                }
                let mut skill_roots = skills::skill_roots(
                    Some(Path::new(&session.cwd)),
                    &self.runtime.skills().skill_home(),
                );
                if let Some(plugin) = endpoint.and_then(|endpoint| endpoint.plugin_dir.as_ref()) {
                    skill_roots.push(plugin.join("skills"));
                }

                let developer_instructions = match lead_prompt {
                    Some(prompt) => Some(self.codex_lead_instructions(prompt, project_path).await),
                    None => {
                        let base = self.codex_developer_instructions(session).await;
                        let agent_prompt =
                            chat_agent.and_then(|snap| snap.system_prompt_appendix(false));
                        combine_prompt_sections(base, agent_prompt)
                    }
                };

                let resume_thread = resumed_id;
                if resume && !starts_over && resume_thread.is_none() {
                    tracing::warn!(
                        "codex session {} has no recorded thread id; starting a new thread \
                         (the model will not have the replayed history)",
                        session.id
                    );
                }

                let resumed = resume_thread.is_some();
                let instructions = developer_instructions.clone();
                let prior_turns = if resume_thread.is_some() {
                    rewinds.kept
                } else {
                    PriorTurns::default()
                };

                let own_auth = lead
                    .as_ref()
                    .and_then(|lead| lead.own_auth.clone())
                    .or(protected_own_auth);
                let (driver, rx) = CodexDriver::spawn(CodexSpawnConfig {
                    codex_bin: bin,
                    cwd: PathBuf::from(&session.cwd),
                    posture,
                    add_dirs,
                    skill_roots,
                    resume: resume_thread,
                    prior_turns,
                    owed_cut,
                    model,
                    effort,
                    ephemeral: false,
                    env,
                    developer_instructions,
                    lead: lead.map(|lead| lead.sandbox),
                    agent_sandbox,
                    mcp_servers: codex_mcp_servers,
                    extra_args,
                })
                .await?;
                if let Some(instructions) = instructions {
                    self.bring_instructions_current(&session.id, &driver, resumed, &instructions)
                        .await;
                }
                // codex 0.156+ resumes a thread in its saved plan mode, and a
                // relaunch never runs phase two to leave it.
                if driver.observed_collab_mode().as_deref() == Some("plan") {
                    driver.set_collab_mode(Some(CollabMode::Default));
                }
                let driver: Arc<dyn AgentDriver> = Arc::new(driver);
                Ok((driver, rx, Some(permission_mode), own_auth))
            }
            Harness::Claude => {
                let claude = self.runtime.binaries.require(BinaryKind::Claude).await?;
                let claude_version = self.claude_version().await;
                let chat_policy = chat_agent
                    .map(ChatAgentSnapshot::protection_policy)
                    .unwrap_or_default();
                if (session.lead || !chat_policy.is_empty())
                    && !claude_version
                        .is_some_and(|version| version >= inject::CLAUDE_HOOK_FAILURE_MIN)
                {
                    let min = inject::CLAUDE_HOOK_FAILURE_MIN
                        .map(|part| part.to_string())
                        .join(".");
                    let found = claude_version.map(|v| v.map(|part| part.to_string()).join("."));
                    if session.lead {
                        return Err(CoreError::LeadTooOld {
                            harness: Harness::Claude,
                            found,
                            min,
                        });
                    }
                    return Err(CoreError::BinaryTooOld {
                        name: "claude".into(),
                        found: found.unwrap_or_else(|| "unknown".into()),
                        min,
                    });
                }
                if chat_policy.has_sandbox() {
                    check_claude_sandbox_settings(
                        &self.runtime.paths.claude_config_dir,
                        Path::new(&session.cwd),
                        &chat_policy,
                    )?;
                }
                let mut add_dirs = self.thoughts_add_dirs(project_path).await?;
                let thoughts_for_helpers = add_dirs.clone();
                let LaunchPolicy::Claude {
                    permission_mode,
                    mut allowed_tools,
                    mut disallowed_tools,
                    mut agent,
                    review_notes,
                } = policy
                else {
                    unreachable!("claude harness yields a claude launch policy")
                };
                let settings = self.runtime.settings.get().await;
                if let Some(prompt) = lead_prompt {
                    let mut lead_agent = lead::agent(prompt.to_string());
                    lead_agent.hooks = self
                        .runtime
                        .agent_control_endpoint
                        .as_ref()
                        .map(|endpoint| inject::lead_guard_hooks(&endpoint.ctl, project_path));
                    agent = Some(lead_agent);
                }
                let library = &settings.agents;
                let helper_ctl = self
                    .runtime
                    .agent_control_endpoint
                    .as_ref()
                    .map(|ep| ep.ctl.clone());
                let store_root = self
                    .runtime
                    .paths
                    .hyprlayer_config_file
                    .parent()
                    .map(|dir| dir.join("agents"));
                let worktree_path = PathBuf::from(&session.cwd);
                let project_root = PathBuf::from(project_path);
                let home_dir = self.runtime.environment.home_dir.clone();
                let need_git = {
                    let wt = worktree_path.clone();
                    let pr = project_root.clone();
                    let home = home_dir.clone();
                    let store = store_root.clone();
                    let lib = library.clone();
                    blocking(move || {
                        Ok(crate::agent_helpers::needed_git_vars(
                            &wt,
                            &pr,
                            &home,
                            store.as_deref(),
                            &lib,
                        ))
                    })
                    .await
                    .unwrap_or_default()
                };
                let git_vars = if need_git.any() {
                    let wt = worktree_path.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::gitops::prompt_git_vars(
                            &wt,
                            need_git.changed_files,
                            need_git.diff,
                            need_git.last_commit,
                        )
                    })
                    .await
                    .unwrap_or_default()
                } else {
                    Default::default()
                };
                let prompt_vars = pipeline::PromptVars {
                    branch: workstream.branch.clone(),
                    base_branch: workstream.base_branch.trim_prefix("origin/").to_string(),
                    changed_files: git_vars.changed_files,
                    diff: git_vars.diff,
                    last_commit: git_vars.last_commit,
                };
                let skill_home = self.runtime.skills().skill_home();
                let reserved_name = agent.as_ref().map(|a| a.name);
                let resolved_helpers = {
                    let wt = worktree_path.clone();
                    let pr = project_root;
                    let home = home_dir.clone();
                    let store = store_root;
                    let lib = library.clone();
                    let ctl = helper_ctl.clone();
                    let parent_protections = (!chat_policy.is_empty()).then(|| chat_policy.clone());
                    let thoughts = thoughts_for_helpers.clone();
                    blocking(move || {
                        Ok(crate::agent_helpers::resolve_claude_helpers(
                            &crate::agent_helpers::HelperResolveInput {
                                worktree: &wt,
                                project_root: &pr,
                                home: &home,
                                skill_home: &skill_home,
                                store_root: store.as_deref(),
                                library: &lib,
                                parent_mode: permission_mode,
                                parent_protections: parent_protections.as_ref(),
                                thoughts_dirs: &thoughts,
                                prompt_vars: &prompt_vars,
                                reserved_agent_name: reserved_name,
                                ctl: ctl.as_deref(),
                                claude_version,
                            },
                        ))
                    })
                    .await
                    .unwrap_or_default()
                };
                for warning in &resolved_helpers.warnings {
                    tracing::warn!("session {}: {warning}", session.id);
                }
                disallowed_tools.extend(resolved_helpers.disallowed_tools);
                // The app owns goals: no native goal can be proposed in its sessions.
                disallowed_tools.push("ProposeGoal".into());
                if !*report_only {
                    allowed_tools.extend(pipeline::thoughts_edit_rules(session.stage, &add_dirs));
                }
                allowed_tools.extend(extra_allowed_tools.iter().cloned());
                disallowed_tools.extend(extra_disallowed_tools.iter().cloned());
                let mut mcp_config = endpoint.map(|endpoint| {
                    allowed_tools.extend(inject::mcp_allow_rules());
                    inject::claude_mcp_config(&endpoint.ctl, &identity_env).to_string()
                });
                #[derive(Default)]
                struct ClaudeChatConfig {
                    tools: Option<Vec<String>>,
                    hooks: Option<serde_json::Value>,
                    guard_policy: Option<crate::agent_helpers::HelperGuardPolicy>,
                    extra_settings: Option<serde_json::Map<String, serde_json::Value>>,
                    strict_mcp_config: bool,
                    prompt: Option<String>,
                }
                let confined_paths = if chat_policy.confined
                    && let Some(snap) = chat_agent
                {
                    Some(resolve_confined_paths(
                        &worktree_path,
                        Path::new(project_path),
                        &thoughts_for_helpers,
                        &home_dir,
                        |k| {
                            self.runtime
                                .environment
                                .var(k)
                                .map(|v| v.to_string_lossy().into_owned())
                        },
                        &snap.name,
                        Harness::Claude,
                    )?)
                } else {
                    None
                };
                let chat_cfg = match chat_agent {
                    Some(snap) => {
                        allowed_tools.extend(snap.claude_mcp_allowed_tools());
                        disallowed_tools.extend(snap.claude_extra_disallowed_tools());
                        if let Some(merged) = snap.claude_merged_mcp_config(mcp_config.as_deref()) {
                            mcp_config = Some(merged);
                        }
                        let guard_policy = snap.claude_guard_policy(
                            permission_mode,
                            confined_paths.as_ref(),
                            &self.runtime.paths.claude_config_dir,
                            &worktree_path,
                        );
                        if !chat_policy.is_empty() && guard_policy.is_some() && helper_ctl.is_none()
                        {
                            return Err(CoreError::ChatAgentSandboxUnavailable {
                                name: snap.name.clone(),
                                harness: Harness::Claude,
                                detail: "the guard hook binary is unavailable".into(),
                            });
                        }
                        ClaudeChatConfig {
                            tools: snap.claude_tools_flag(),
                            hooks: snap.hooks.clone(),
                            guard_policy,
                            extra_settings: snap.claude_sandbox_settings(
                                confined_paths.as_ref(),
                                &self.runtime.paths.claude_config_dir,
                                &worktree_path,
                            ),
                            strict_mcp_config: !chat_policy.is_empty(),
                            prompt: snap.system_prompt_appendix(true),
                        }
                    }
                    None => ClaudeChatConfig::default(),
                };
                let ClaudeChatConfig {
                    tools: chat_tools,
                    hooks: chat_hooks,
                    guard_policy: chat_guard_policy,
                    extra_settings: chat_extra_settings,
                    strict_mcp_config,
                    prompt: chat_prompt,
                } = chat_cfg;

                let path = self.runtime.binaries.augmented_path().await;
                let mut env = vec![("PATH".to_string(), path.to_string_lossy().into_owned())];
                let claude_cfg = settings.providers.claude;
                env.extend(crate::runtime::providers::claude_auth_env(&claude_cfg));
                // A daemonized server has no SSH_AUTH_SOCK of its own; without this an
                // agent's own `git push` fails where a terminal's succeeds (ADR-0009 §7).
                env.extend(self.runtime.environment.overlay_env());
                env.extend(identity_env);
                if chat_policy.network_off {
                    env.extend(
                        SANDBOX_CARGO_ENV
                            .into_iter()
                            .map(|(k, v)| (k.to_string(), v.to_string())),
                    );
                }
                if session.lead {
                    let scratch = self
                        .runtime
                        .agent_control()
                        .write_scope_of(&session.id, project_path)
                        .await?
                        .scratch;
                    env.push((
                        lead::LEAD_SCRATCH_ENV.into(),
                        scratch.to_string_lossy().into_owned(),
                    ));
                    add_dirs.push(scratch);
                }

                // WHY: claude refuses `--session-id` for an id that has a file, and `--resume` for
                // a file with no whole message in it.
                let known = match self.leftover(session).await {
                    Leftover::Read => true,
                    Leftover::None => session.provider_session_id.is_some(),
                    Leftover::Unread(file) => {
                        history::set_aside(&file, "unread")?;
                        false
                    }
                };
                let start = match resume {
                    true => self.claude_start(session, rewinds).await,
                    false => Start::Whole { agrees: true },
                };
                let aside = match start {
                    Start::Fresh => Some(history::set_all_aside(
                        &session.id,
                        &self.runtime.paths.claude_config_dir,
                        Path::new(&session.cwd),
                    )?),
                    _ => None,
                };
                let (known, resume_at, rewound) = match start {
                    Start::Whole { agrees } => (known, None, agrees),
                    Start::At(row) => (true, Some(row), true),
                    Start::Fresh => (false, None, true),
                };

                let base_prompt = review_notes
                    .then(|| pipeline::review_notes_instruction(&session.workstream_id));
                let config = SpawnConfig {
                    claude_bin: claude,
                    cwd: PathBuf::from(&session.cwd),
                    session_id: session.id.clone(),
                    permission_mode,
                    allowed_tools,
                    disallowed_tools,
                    tools: chat_tools,
                    chat_hooks,
                    chat_guard_policy,
                    extra_settings: chat_extra_settings,
                    strict_mcp_config,
                    add_dirs,
                    resume: (resume && known).then(|| session.id.clone()),
                    resume_at,
                    rewound,
                    fork: false,
                    max_budget_usd: *max_budget_usd,
                    model,
                    effort,
                    chrome: claude_cfg.chrome_enabled,
                    auto_compact_window: session.lead.then_some(lead::CLAUDE_AUTO_COMPACT_WINDOW),
                    agent,
                    helper_agents: resolved_helpers.entries,
                    helper_ctl,
                    append_system_prompt: combine_prompt_sections(base_prompt, chat_prompt),
                    fresh_system_prompt: session.lead,
                    env,
                    claude_config_dir: Some(self.runtime.paths.claude_config_dir.clone()),
                    claude_managed_settings_files: self
                        .runtime
                        .paths
                        .claude_managed_settings_files
                        .clone(),
                    home_dir: Some(self.runtime.environment.home_dir.clone()),
                    mcp_config,
                    has_hyprlayer_mcp: endpoint.is_some(),
                    plugin_dir: endpoint.and_then(|endpoint| endpoint.plugin_dir.clone()),
                    launch_dir: self.runtime.pty_agents.chat_launch_dir(),
                    claude_version,
                };
                let whole = config.resume_at.is_some().then(|| config.clone());
                let (mut driver, mut rx) = match ClaudeDriver::spawn(config) {
                    Ok(spawned) => spawned,
                    Err(e) => {
                        aside.into_iter().for_each(Aside::put_back);
                        return Err(e);
                    }
                };
                if let Some(whole) = whole
                    && !driver
                        .took_resume_point(permission_mode, self.resume_wait())
                        .await?
                {
                    let told = SessionEvent::ProtocolError {
                        detail:
                            "Claude could not drop the removed turns, so it still remembers them"
                                .into(),
                        raw: driver.stderr_tail(),
                    };
                    self.runtime.session_actors.log(&session.id, told).await;
                    (driver, rx) = ClaudeDriver::spawn(SpawnConfig {
                        resume_at: None,
                        rewound: false,
                        launch_dir: self.runtime.pty_agents.chat_launch_dir(),
                        ..whole
                    })?;
                }
                let driver: Arc<dyn AgentDriver> = Arc::new(driver);
                Ok((driver, rx, Some(permission_mode), None))
            }
            Harness::Antigravity => {
                let bin = self
                    .runtime
                    .binaries
                    .require(BinaryKind::Antigravity)
                    .await?;
                let mut add_dirs = self.thoughts_add_dirs(project_path).await?;
                let thoughts_roots = add_dirs.clone();
                let LaunchPolicy::Antigravity {
                    permission_mode,
                    posture,
                    review_notes,
                } = policy
                else {
                    unreachable!("antigravity harness yields an antigravity launch policy")
                };

                let mcp_servers = endpoint
                    .map(|endpoint| {
                        vec![inject::antigravity_acp_mcp_server(
                            &endpoint.ctl,
                            &identity_env,
                        )]
                    })
                    .unwrap_or_default();

                let mut env = self.runtime.child_env().await;
                env.extend(identity_env);

                let plugin_dir = endpoint.and_then(|e| e.plugin_dir.as_deref());
                struct AgyLaunchParts {
                    posture: AgyPosture,
                    guard_policy: AgyGuardPolicy,
                    shell_check: Option<crate::antigravity::ShellCheck>,
                    launch_dir: Option<PathBuf>,
                    lead_ask: Option<LeadAskEvaluator>,
                    append_system_prompt: Option<String>,
                    lead_system_prompt: Option<String>,
                }
                let parts = if session.lead {
                    self.require_lead_antigravity_version().await?;
                    let ctl_endpoint =
                        self.runtime
                            .agent_control_endpoint
                            .as_ref()
                            .ok_or_else(|| CoreError::OutputParse {
                                program: "antigravity".into(),
                                detail:
                                    "Antigravity Lead guard requires the hyprlayer-server binary"
                                        .into(),
                            })?;
                    let scratch = self
                        .runtime
                        .agent_control()
                        .write_scope_of(&session.id, project_path)
                        .await?
                        .scratch;
                    add_dirs.push(scratch.clone());
                    env.push((
                        lead::LEAD_SCRATCH_ENV.into(),
                        scratch.to_string_lossy().into_owned(),
                    ));
                    let posture = AgyPosture::for_lead(permission_mode);
                    let dir = self.runtime.pty_agents.chat_launch_dir();
                    let lead_guard_config = AgyLeadGuardConfig {
                        checkout: PathBuf::from(project_path),
                        protected_roots: vec![dir.clone()],
                    };
                    let launch_dir = match agy_guard::write_lead_guard_dir(
                        &dir,
                        &ctl_endpoint.ctl,
                        &lead_guard_config,
                        plugin_dir,
                    ) {
                        Ok(agy_dir) => {
                            add_dirs.push(agy_dir);
                            Some(dir)
                        }
                        Err(e) => {
                            let _ = std::fs::remove_dir_all(&dir);
                            return Err(e);
                        }
                    };
                    let rt = self.runtime.handle.clone();
                    let sid = session.id.clone();
                    let project = project_path.to_string();
                    let check = ctl_endpoint.lead_ask_check;
                    let lead_ask: LeadAskEvaluator = Arc::new(move |tool_name, args, cwd| {
                        let rt = rt.clone();
                        let sid = sid.clone();
                        let project = project.clone();
                        let config = lead_guard_config.clone();
                        Box::pin(async move {
                            let scope = match rt.upgrade() {
                                Some(rt) => {
                                    rt.agent_control().write_scope_of(&sid, &project).await.ok()
                                }
                                None => None,
                            };
                            match tokio::task::spawn_blocking(move || {
                                (check)(&config, scope.as_ref(), &tool_name, args.as_ref(), &cwd)
                            })
                            .await
                            {
                                Ok(refusal) => refusal,
                                Err(_) => Some(
                                    "The Lead's guard could not run, so it refused this tool call."
                                        .into(),
                                ),
                            }
                        })
                    });
                    let lead_system_prompt = match lead_prompt {
                        Some(prompt) => Some(
                            self.antigravity_lead_instructions(prompt, project_path)
                                .await,
                        ),
                        None => None,
                    };
                    AgyLaunchParts {
                        posture,
                        guard_policy: AgyGuardPolicy::default(),
                        shell_check: None,
                        launch_dir,
                        lead_ask: Some(lead_ask),
                        append_system_prompt: None,
                        lead_system_prompt,
                    }
                } else {
                    let (agy_allowed_tools, agy_disallowed_tools) = chat_agent
                        .map(ChatAgentSnapshot::agy_tool_restrictions)
                        .unwrap_or((None, Vec::new()));
                    let agy_rules = chat_agent
                        .map(|snap| snap.rules.clone())
                        .unwrap_or_default();
                    let mut guard_policy = AgyGuardPolicy {
                        stage_guard: posture.stage_guard(),
                        dont_ask: posture.dont_ask,
                        report_only: *report_only,
                        thoughts_roots,
                        protected_roots: Vec::new(),
                        allowed_tools: agy_allowed_tools,
                        disallowed_tools: agy_disallowed_tools,
                        rules: agy_rules,
                        allowed_delegates: chat_agent
                            .and_then(|snap| snap.resolved_delegates.clone()),
                        denied_delegates: chat_agent
                            .map(|snap| snap.denied_delegates.clone())
                            .unwrap_or_default(),
                    };
                    let posture = posture.with_tool_guard(guard_policy.has_tool_restrictions());
                    let launch_dir = if posture.needs_hook() {
                        let guard_detail = if posture.stage_guard()
                            != crate::antigravity::AgyStageGuard::None
                            || posture.dont_ask
                        {
                            "Antigravity stage guard requires the hyprlayer-server binary"
                        } else {
                            "Antigravity agent tool guard requires the hyprlayer-server binary"
                        };
                        let ctl_endpoint = self
                            .runtime
                            .agent_control_endpoint
                            .as_ref()
                            .ok_or_else(|| CoreError::OutputParse {
                                program: "antigravity".into(),
                                detail: guard_detail.into(),
                            })?;
                        let dir = self.runtime.pty_agents.chat_launch_dir();
                        guard_policy.protected_roots.push(dir.clone());
                        match agy_guard::write_stage_guard_dir(
                            &dir,
                            &ctl_endpoint.ctl,
                            &guard_policy,
                            plugin_dir,
                        ) {
                            Ok(agy_dir) => {
                                add_dirs.push(agy_dir);
                                Some(dir)
                            }
                            Err(e) => {
                                let _ = std::fs::remove_dir_all(&dir);
                                return Err(e);
                            }
                        }
                    } else if let Some(plugin_dir) = plugin_dir {
                        let dir = self.runtime.pty_agents.chat_launch_dir();
                        match agy_guard::write_plugin_dir(&dir, plugin_dir) {
                            Ok(agy_dir) => {
                                add_dirs.push(agy_dir);
                                Some(dir)
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "antigravity session {} launches without plugin dir: {e}",
                                    session.id
                                );
                                let _ = std::fs::remove_dir_all(&dir);
                                None
                            }
                        }
                    } else {
                        None
                    };
                    let base_prompt = review_notes
                        .then(|| pipeline::review_notes_instruction(&session.workstream_id));
                    let agent_prompt =
                        chat_agent.and_then(|snap| snap.system_prompt_appendix(false));
                    AgyLaunchParts {
                        posture,
                        guard_policy,
                        shell_check: (self.runtime.agent_control_endpoint.as_ref())
                            .map(|endpoint| endpoint.stage_shell_check),
                        launch_dir,
                        lead_ask: None,
                        append_system_prompt: combine_prompt_sections(base_prompt, agent_prompt),
                        lead_system_prompt: None,
                    }
                };

                let resume_session = resumed_id;
                if resume && !starts_over && resume_session.is_none() {
                    tracing::warn!(
                        "antigravity session {} has no recorded conversation id; starting a new one",
                        session.id
                    );
                }
                let prior_thread_tokens = if resume {
                    let (db, sid) = (self.runtime.db.clone(), session.id.clone());
                    blocking(move || db.session_last_thread_tokens(&sid))
                        .await
                        .unwrap_or(0)
                } else {
                    0
                };

                let owed = match &resume_session {
                    Some(_) => self.owed_stop_note(&session.id).await,
                    None => Debt::None,
                };

                let on_title: Arc<dyn Fn(String) + Send + Sync> = {
                    let db = self.runtime.db.clone();
                    let events = self.runtime.events.clone();
                    let session_id = session.id.clone();
                    let workstream_id = session.workstream_id.clone();
                    Arc::new(move |title: String| {
                        let db = db.clone();
                        let events = events.clone();
                        let session_id = session_id.clone();
                        let workstream_id = workstream_id.clone();
                        tokio::spawn(async move {
                            let written = blocking(move || {
                                if !db.set_session_title_if_unset(&session_id, &title)? {
                                    return Ok(None);
                                }
                                db.get_session(&session_id)
                            })
                            .await;
                            if let Ok(Some(session)) = written {
                                let _ = events.send(RuntimeEvent::SessionLifecycle {
                                    session_id: session.id,
                                    workstream_id,
                                    state: session.state,
                                });
                            }
                        });
                    })
                };

                let (driver, rx) = AgyDriver::spawn(AgySpawnConfig {
                    agy_bin: bin,
                    cwd: PathBuf::from(&session.cwd),
                    stage: session.stage,
                    permission_mode,
                    posture: parts.posture,
                    policy: parts.guard_policy,
                    shell_check: parts.shell_check,
                    agy_settings_paths: agy_guard::antigravity_settings_paths(
                        &self.runtime.environment.home_dir,
                        Some(Path::new(project_path)),
                        Path::new(&session.cwd),
                    ),
                    prior_thread_tokens,
                    owed,
                    add_dirs,
                    mcp_servers,
                    resume: resume_session,
                    owed_cut,
                    model,
                    effort,
                    append_system_prompt: parts.append_system_prompt,
                    lead_system_prompt: parts.lead_system_prompt,
                    lead_ask: parts.lead_ask,
                    env,
                    launch_dir: parts.launch_dir,
                    on_title: Some(on_title),
                    created_session_id: None,
                })
                .await?;
                let driver: Arc<dyn AgentDriver> = Arc::new(driver);
                Ok((driver, rx, Some(permission_mode), None))
            }
        }
    }

    fn resume_wait(&self) -> Duration {
        (self.runtime.environment.var(RESUME_WAIT_ENV))
            .and_then(|wait| wait.to_str()?.parse().ok())
            .filter(|&ms| ms > 0)
            .map_or(claude_driver::RESUME_WAIT, Duration::from_millis)
    }

    async fn claude_start(&self, session: &Session, rewinds: Rewinds) -> Start {
        let config = self.runtime.paths.claude_config_dir.clone();
        let (id, cwd) = (session.id.clone(), PathBuf::from(&session.cwd));
        tokio::task::spawn_blocking(move || claude_driver::start(&id, &config, &cwd, &rewinds))
            .await
            .unwrap_or(Start::Whole { agrees: false })
    }

    async fn stay_stopped(&self, session: &Session, driver: &dyn AgentDriver) {
        let settled = self.runtime.session_actors.settle_arrivals(&session.id);
        let settled = settled.await;
        let (db, id, harness) = (self.runtime.db.clone(), session.id.clone(), session.harness);
        let read = blocking(move || Ok(stop_stands(harness, &db.session_turn_log(&id)?))).await;
        let told = settled.and(read).and_then(|stands| match stands {
            true => driver.stay_stopped(),
            false => Ok(()),
        });
        if let Err(e) = told {
            tracing::warn!(
                "session {}: not told its stop still stands: {e}",
                session.id
            );
        }
    }

    async fn owed_stop_note(&self, session_id: &str) -> Debt {
        let settled = (self.runtime.session_actors)
            .settle_arrivals(session_id)
            .await;
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let read = blocking(move || {
            Ok(debt_after(
                db.session_turn_log(&id)?,
                db.session_stops(&id)?,
            ))
        })
        .await;
        settled.and(read).unwrap_or_else(|e| {
            tracing::warn!("session {session_id}: could not tell if a stopped turn is owed: {e}");
            Debt::Stopped
        })
    }

    /// A resumed codex thread keeps the developer instructions it started with, so ones that
    /// changed since are appended to its history. A failure leaves the hash, to try again next launch.
    async fn bring_instructions_current(
        &self,
        session_id: &str,
        driver: &CodexDriver,
        resumed: bool,
        instructions: &str,
    ) {
        let hash = format!("{:x}", Sha256::digest(instructions.as_bytes()));
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        let held = match blocking(move || db.session_instructions_hash(&id)).await {
            Ok(held) => held,
            Err(e) => {
                tracing::warn!("session {session_id}: could not read its instructions hash: {e}");
                return;
            }
        };
        if held.as_deref() == Some(hash.as_str()) {
            return;
        }
        if resumed {
            if let Err(e) = driver.replace_developer_instructions(instructions).await {
                tracing::warn!("session {session_id}: its thread keeps its old instructions: {e}");
                return;
            }
            tracing::info!("session {session_id}: gave its resumed thread the new instructions");
        }
        let (db, id) = (self.runtime.db.clone(), session_id.to_string());
        if let Err(e) = blocking(move || db.set_session_instructions_hash(&id, &hash)).await {
            tracing::warn!("session {session_id}: could not record its instructions hash: {e}");
        }
    }

    async fn claude_version(&self) -> Option<[u64; 3]> {
        let status = self.runtime.binaries.status(BinaryKind::Claude).await;
        status.version.as_deref().and_then(parse_semver)
    }

    /// The MCP `-c` keys were probed on 0.164; nothing proves older codex accepts them.
    async fn codex_supports_mcp(&self) -> bool {
        let status = self.runtime.binaries.status(BinaryKind::Codex).await;
        let version = status.version.as_deref().and_then(parse_semver);
        let supported = version.is_some_and(|v| v >= inject::CODEX_HOOKS_MIN);
        if !supported {
            tracing::info!(
                "codex {} gets no MCP server: it predates 0.164",
                status.version.as_deref().unwrap_or("of unknown version")
            );
        }
        supported
    }

    pub async fn rewind(&self, request: RewindSessionRequest) -> Result<RewindSessionOutcome> {
        let RewindSessionRequest {
            session,
            workstream,
            user_turn,
            permission_mode,
        } = request;
        let session_id = session.id.clone();

        let op = self.op_lock(&session_id).await;
        let _op_guard = op.lock().await;
        self.finish_asked_rewind(&session_id).await?;

        let cutoff = {
            let db = self.runtime.db.clone();
            let id = session_id.clone();
            let n = user_turn as usize;
            blocking(move || db.nth_user_message_seq(&id, n)).await?
        }
        .ok_or(CoreError::UserTurnNotFound {
            session_id: session_id.clone(),
            user_turn,
        })?;

        let live = self
            .runtime
            .session_registry
            .get(&session_id)
            .await
            .map(|driver| (driver, user_turn as usize));

        // WHY: claude refuses to rewind with a message queued, and one left there would run after it.
        let waiting = live.as_ref().map_or_else(Vec::new, |(d, _)| d.waiting());
        let mut taken_back = Vec::new();
        if let Some((driver, _)) = &live {
            for id in waiting.iter().rev() {
                if matches!(driver.cancel_queued_message(id).await, Ok(true)) {
                    taken_back.insert(0, id.clone());
                }
            }
        }
        let in_place = !waiting.is_empty();
        let (binary, actors) = (session.harness.as_str(), &self.runtime.session_actors);
        let rewound = self
            .runtime
            .session_actors
            .rewind(&session_id, cutoff, live, waiting.clone())
            .await;
        let rewound = match rewound {
            Err(e) if !matches!(self.asked_rewind(&session_id).await, Ok(None)) => {
                self.end_uncut(&session_id).await;
                return Err(e);
            }
            rewound => rewound,
        };
        // WHY: an app that doesn't know `Rewound.taken_back` learns from this that they went unread.
        let unread = match &rewound {
            Ok(outcome) => (waiting.into_iter())
                .filter(|id| outcome.taken_back.contains(id))
                .collect(),
            Err(_) => taken_back,
        };
        for id in &unread {
            actors.log(&session_id, agent::declined(id)).await;
        }
        super::held::send_dropped(self.runtime, &session_id, unread).await;
        let outcome = rewound.map_err(|e| {
            if !in_place {
                return e;
            }
            tracing::info!("session {session_id}: not rewound, with messages waiting: {e}");
            CoreError::RewindRefused {
                binary: binary.into(),
            }
        })?;
        tracing::debug!(
            session_id = %session_id,
            epoch = outcome.epoch,
            restart_seq = outcome.restart_seq,
            live = ?outcome.live,
            "session rewound"
        );
        if outcome.live == Some(LiveRewind::Done) {
            return Ok(RewindSessionOutcome {
                session,
                reach: RewindReach::InPlace,
            });
        }

        let params = LaunchSessionParams {
            session: session.clone(),
            project_path: workstream.project_path,
            model: None,
            effort: None,
            permission_mode,
            resume: true,
            boundary_on_relaunch: false,
            max_budget_usd: None,
            extra_allowed_tools: Vec::new(),
            extra_disallowed_tools: Vec::new(),
            report_only: false,
        };
        let (_wait, mut stop) = self.begin_resume(&session_id).await;
        let launched = match self
            .kill_and_await_exit_or_stop(&session_id, &mut stop)
            .await
        {
            Ok(()) => self.launch_checked(params, Some(stop.seq())).await,
            Err(e) => Err(e),
        };

        let driver = match launched {
            Ok(driver) => driver,
            Err(e) => {
                // WHY: a harness that lost some turns no longer matches the chat put back.
                if outcome.live != Some(LiveRewind::Partly) {
                    let _ = self
                        .runtime
                        .session_actors
                        .restore_after_failed_relaunch(
                            &session_id,
                            cutoff,
                            outcome.removed,
                            outcome.removed_stops,
                        )
                        .await;
                }
                return Err(e);
            }
        };

        Ok(RewindSessionOutcome {
            session,
            reach: match driver.rewound() {
                true => RewindReach::Relaunched,
                false => RewindReach::LogOnly,
            },
        })
    }
}

struct CodexLead {
    env: Vec<(String, String)>,
    args: Vec<String>,
    sandbox: LeadSandbox,
    own_auth: Option<CodexLeadAuth>,
}

const CODEX_MODEL_KEYS: [&str; 4] = [
    "model",
    "model_provider",
    "model_reasoning_effort",
    "model_reasoning_summary",
];

/// None of these holds a credential: `env_key` names the variable that does.
const CODEX_PROVIDER_KEYS: [&str; 5] = [
    "name",
    "base_url",
    "wire_api",
    "env_key",
    "requires_openai_auth",
];

fn safe_config_text(source: &Path) -> std::io::Result<Option<String>> {
    let Ok(text) = std::fs::read_to_string(source) else {
        return Ok(None);
    };
    let safe = codex_safe_config(&text.parse().map_err(std::io::Error::other)?);
    (!safe.is_empty())
        .then(|| toml::to_string(&safe).map_err(std::io::Error::other))
        .transpose()
}

fn is_codex_resume_state_file(name: &str) -> bool {
    name == "history.jsonl"
        || [
            "state_",
            "thread_history_",
            "turn_metadata_",
            "logs_",
            "goals_",
            "memories_",
            "queue_",
        ]
        .iter()
        .any(|prefix| {
            name.starts_with(prefix)
                && (name.ends_with(".sqlite")
                    || name.ends_with(".sqlite-wal")
                    || name.ends_with(".sqlite-shm")
                    || name.ends_with(".sqlite-journal"))
        })
}

fn prepare_protected_codex_dir(home: &Path, user_auth: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(home) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        lead_dirs::remove_path_force(home)?;
        return Ok(());
    }
    lead_dirs::ensure_dir_writable(home)?;
    if home.join("own-sign-in").is_file() {
        return Ok(());
    }
    let auth = home.join("auth.json");
    if let Ok(auth_meta) = std::fs::symlink_metadata(&auth) {
        let valid_link = auth_meta.file_type().is_symlink()
            && (std::fs::read_link(&auth).is_ok_and(|target| target == user_auth)
                || std::fs::canonicalize(&auth)
                    .and_then(|a| Ok(a == std::fs::canonicalize(user_auth)?))
                    .unwrap_or(false));
        if !valid_link {
            lead_dirs::remove_path_force(&auth)?;
        }
    }
    Ok(())
}

fn sanitize_isolated_codex_home(home: &Path, own_sign_in: bool) -> std::io::Result<()> {
    lead_dirs::ensure_dir_writable(home)?;
    for entry in std::fs::read_dir(home)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            lead_dirs::remove_path_force(&path)?;
            continue;
        };
        let keep = match name.as_str() {
            "auth.json" => true,
            "sessions" | "archived_sessions" => !meta.file_type().is_symlink() && meta.is_dir(),
            "own-sign-in" | "last-launch" | "settled-press.json" => {
                own_sign_in && !meta.file_type().is_symlink() && meta.is_file()
            }
            other if is_codex_resume_state_file(other) => {
                !meta.file_type().is_symlink() && meta.is_file()
            }
            _ => false,
        };
        if !keep {
            lead_dirs::remove_path_force(&path)?;
        }
    }
    Ok(())
}

fn sync_codex_safe_config(source: &Path, home: &Path) -> std::io::Result<()> {
    lead_dirs::ensure_dir_writable(home)?;
    let wanted = safe_config_text(source)?.unwrap_or_default();
    let config = home.join("config.toml");
    if std::fs::read_to_string(&config).unwrap_or_default() == wanted {
        return Ok(());
    }
    let next = home.join(format!(".config-{}.toml", uuid::Uuid::new_v4()));
    let replaced = std::fs::write(&next, wanted).and_then(|()| std::fs::rename(&next, &config));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&next);
    }
    replaced
}

/// The user's model and provider choice, with nothing that could carry a literal credential.
fn codex_safe_config(user: &toml::Table) -> toml::Table {
    let pick = |table: &toml::Table, keys: &[&str]| -> toml::Table {
        keys.iter()
            .filter_map(|key| Some((key.to_string(), table.get(*key)?.clone())))
            .collect()
    };
    let provider = user
        .get("model_provider")
        .and_then(toml::Value::as_str)
        .and_then(|name| {
            let table = user.get("model_providers")?.get(name)?.as_table()?;
            let mut provider = pick(table, &CODEX_PROVIDER_KEYS);
            if let Some(toml::Value::String(url)) = provider.get_mut("base_url") {
                *url = without_url_credentials(url);
            }
            let named = toml::Table::from_iter([(name.to_string(), provider.into())]);
            Some(("model_providers".to_string(), named.into()))
        });
    pick(user, &CODEX_MODEL_KEYS)
        .into_iter()
        .chain(provider)
        .collect()
}

/// A URL that does not parse is dropped whole, so codex fails rather than guess at it.
fn without_url_credentials(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return String::new();
    };
    if parsed.username().is_empty() && parsed.password().is_none() && parsed.query().is_none() {
        return url.to_string();
    }
    // Both fail only for a URL with no host, which holds no user or password.
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.to_string()
}

#[expect(clippy::too_many_arguments)]
fn spawn_relay(
    mut rx: broadcast::Receiver<SessionEvent>,
    ingress: Ingress,
    runtime: Weak<HyprlayerRuntime>,
    session_id: String,
    harness: Harness,
    driver: Weak<dyn AgentDriver>,
    tells_reads: bool,
    own_codex_sign_in: Option<CodexLeadAuth>,
    token: Option<TokenGuard>,
) {
    // The driver's broadcast drops what a slow reader misses, so it is drained at once
    // and a stalled actor holds events here instead of losing them.
    let (buffered, mut pending) = mpsc::unbounded_channel();
    let lag_id = session_id.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let terminal = matches!(event, SessionEvent::Exited { .. });
                    if buffered.send(event).is_err() || terminal {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("session {lag_id} relay lagged {n} events");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    tokio::spawn(async move {
        // Revoked when the relay ends, not when this function returns.
        let _token = token;
        let mut dropped = Vec::new();
        let mut shown = HashSet::new();
        let mut came_up = false;
        while let Some(event) = pending.recv().await {
            let rt = runtime.upgrade();
            let event = match &rt {
                Some(rt) => name_sender(rt, event).await,
                None => event,
            };
            let terminal = matches!(event, SessionEvent::Exited { .. });
            let crashed_at_start = !came_up
                && matches!(
                    &event,
                    SessionEvent::Exited {
                        outcome: ExitOutcome::Crashed | ExitOutcome::SpawnFailed,
                        ..
                    }
                );
            if matches!(event, SessionEvent::Init { .. }) && !came_up {
                came_up = true;
                if let Some(rt) = &rt {
                    rt.session_registry.forget_start_crashes(&session_id).await;
                }
            }
            // A harness drops a message ahead of its turn's end or its exit; a resend waits for the
            // turn's end, since an exiting harness would take it and never read it.
            if let SessionEvent::CommandLifecycle {
                command_uuid,
                state,
                ..
            } = &event
                && state == "cancelled"
            {
                dropped.push(command_uuid.clone());
            }
            let turn_ended = matches!(event, SessionEvent::TurnDone { .. });
            if let Some(rt) = &rt {
                if let Some(auth) = &own_codex_sign_in {
                    match &event {
                        SessionEvent::AssistantText {
                            auth_required: true,
                            ..
                        } => rt.lead_codex_sign_in.mark_rejected(auth),
                        SessionEvent::TurnDone {
                            turn_status: Some(status),
                            ..
                        } if status == "completed" => {
                            rt.lead_codex_sign_in.mark_working(&auth.home)
                        }
                        _ => {}
                    }
                }
                // Keeps a resume asking for the new mode from relaunching.
                if let SessionEvent::PermissionModeChanged { mode } = event {
                    let _changing = rt.lead_clearance.write().await;
                    rt.session_registry
                        .set_permission_mode(&session_id, mode)
                        .await;
                }
            }
            let read = read_id(&event, tells_reads, &mut shown);
            if let Some(id) = read {
                if matches!(event, SessionEvent::UserMessage { .. })
                    && ingress.send(event).await.is_err()
                {
                    break;
                }
                if let Some(rt) = &rt {
                    super::held::read(rt, &session_id, &id).await;
                }
                continue;
            }
            // A detach is a relaunch or a server stop, which resends what it held; after any other
            // exit only messages no one would hear about wait for the next relaunch.
            let undelivered =
                matches!(&event, SessionEvent::Exited { outcome, .. } if outcome.is_reportable());
            let killed = matches!(
                event,
                SessionEvent::Exited {
                    outcome: ExitOutcome::Killed,
                    ..
                }
            );
            if ingress.send(event).await.is_err() {
                break;
            }
            if turn_ended
                && !dropped.is_empty()
                && let Some(rt) = &rt
            {
                super::held::send_dropped(rt, &session_id, std::mem::take(&mut dropped)).await;
            }
            if terminal {
                if let Some(rt) = &rt {
                    if killed {
                        super::held::drop_persons(rt, &session_id).await;
                    }
                    rt.session_registry.remove(&session_id, &driver).await;
                    if crashed_at_start
                        && rt.session_registry.crashed_at_start(&session_id).await
                            == START_CRASH_LIMIT
                    {
                        tracing::warn!(
                            "session {session_id}: {} exited before it started {START_CRASH_LIMIT} times in a row; not relaunching it until a retry",
                            harness.as_str()
                        );
                        let notice = failure_notice(&start_crash_error(harness, START_CRASH_LIMIT));
                        let _ = ingress.send(failed_start(&notice)).await;
                    }
                    if undelivered {
                        super::held::report_undelivered(
                            rt,
                            &session_id,
                            true,
                            "the session exited before reading it",
                        )
                        .await;
                    }
                }
                break;
            }
        }
    });
}

fn read_id(event: &SessionEvent, tells_reads: bool, shown: &mut HashSet<String>) -> Option<String> {
    match event {
        SessionEvent::UserMessage {
            client_message_id: Some(id),
            ..
        } if tells_reads => {
            shown.insert(id.clone());
            None
        }
        SessionEvent::UserMessage {
            client_message_id, ..
        } => client_message_id.clone(),
        SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            cause: None,
        } if state == "started" => shown.take(command_uuid),
        _ => None,
    }
}

async fn name_sender(rt: &HyprlayerRuntime, event: SessionEvent) -> SessionEvent {
    let SessionEvent::CommandLifecycle {
        cause: Some(CommandCause::Message { pid: Some(pid), .. }),
        ..
    } = &event
    else {
        return event;
    };
    let Some(id) = rt.session_registry.session_of(*pid).await else {
        return event;
    };
    let label = match rt.sessions().get(&id).await {
        Ok(Some(session)) => Some(session_label(&session)),
        _ => None,
    };
    match event {
        SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            cause:
                Some(CommandCause::Message {
                    from,
                    text,
                    address,
                    ..
                }),
        } => SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            cause: Some(CommandCause::Message {
                from: label.unwrap_or(from),
                text,
                agent_id: Some(id),
                address,
                pid: None,
            }),
        },
        other => other,
    }
}

const START_CRASH_LIMIT: u32 = 3;
const RESUME_WAIT_ENV: &str = "HYPRLAYER_CLAUDE_RESUME_WAIT_MS";
const START_CRASH_PAUSE: Duration = Duration::from_secs(1);

fn start_crash_error(harness: Harness, crashes: u32) -> CoreError {
    CoreError::HarnessCrashedAtStart {
        binary: harness.as_str().to_string(),
        crashes,
    }
}

fn failure_notice(error: &CoreError) -> String {
    match error.remedy() {
        Some(remedy) => format!("{error} {remedy}"),
        None => error.to_string(),
    }
}

fn failed_start(reason: &str) -> SessionEvent {
    SessionEvent::Exited {
        outcome: ExitOutcome::SpawnFailed,
        code: None,
        stderr_tail: reason.to_string(),
    }
}

/// No init, and the start ended failed: no failed exit means a harness is still coming up with
/// the prompt, as in a restart before its init.
fn plain_docs(docs: &[String]) -> Result<()> {
    match docs.iter().find(|doc| doc.chars().any(char::is_control)) {
        Some(doc) => Err(CoreError::InvalidPath { path: doc.clone() }),
        None => Ok(()),
    }
}

fn combine_prompt_sections(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn is_explicit_default_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.trim().eq_ignore_ascii_case("default"))
}

fn provider_default_model(
    providers: &crate::settings::ProviderSettings,
    harness: Harness,
) -> Option<String> {
    let model = match harness {
        Harness::Claude => providers.claude.default_model.as_deref(),
        Harness::Codex => providers.codex.default_model.as_deref(),
        Harness::Opencode => providers
            .opencode
            .default_model
            .as_deref()
            .or(providers.ollama.default_model.as_deref()),
        Harness::Antigravity => providers.antigravity.default_model.as_deref(),
    };
    model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

fn provider_default_effort(
    providers: &crate::settings::ProviderSettings,
    harness: Harness,
    model: Option<&str>,
) -> Option<String> {
    let effort = match harness {
        Harness::Claude => providers.claude.default_effort.as_deref(),
        Harness::Codex => providers.codex.default_effort.as_deref(),
        Harness::Opencode => None,
        Harness::Antigravity => providers.antigravity.default_effort.as_deref(),
    }?;
    normalize_effort(effort, harness, model)
}

fn owes_first_turn(log: &[SessionLogEntry]) -> bool {
    if log
        .iter()
        .any(|e| matches!(e.event, SessionEvent::Init { .. }))
    {
        return false;
    }
    let failed = log.iter().rev().find_map(|e| match &e.event {
        SessionEvent::Exited { outcome, .. } => Some(*outcome),
        _ => None,
    });
    matches!(
        failed,
        Some(ExitOutcome::SpawnFailed | ExitOutcome::Crashed)
    )
}

fn write_private_launch_file(dir: &Path, name: &str, contents: &[u8]) -> Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let path = dir.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        builder.mode(0o700);
        options.mode(0o600);
        builder.create(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let mut file = options.open(&path)?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        std::io::Write::write_all(&mut file, contents)?;
    }
    #[cfg(not(unix))]
    {
        builder.create(dir)?;
        std::io::Write::write_all(&mut options.open(&path)?, contents)?;
    }
    Ok(path)
}
