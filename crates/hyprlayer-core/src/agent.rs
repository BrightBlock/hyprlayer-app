use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};

use tokio::sync::broadcast;

pub use hyprlayer_models::agent::Harness;
use hyprlayer_models::agent::{PermissionMode, Stage};
use hyprlayer_models::session::{
    ClientRef, ExitOutcome, PriorTurns, QuestionAnswers, SessionEvent, WITHDRAWN,
};
use hyprlayer_models::{ContextBreakdown, LeadWriteScope};
use serde::{Deserialize, Serialize};

use crate::antigravity::{AgyDriver, AgyPosture};
use crate::claude::ClaudeDriver;
use crate::codex::{CodexDriver, CollabMode};
use crate::error::{CoreError, Result};

const KILL_NONE: u8 = 0;
const KILL_USER: u8 = 1;
const KILL_DETACH: u8 = 2;

/// A spawner's reply to its child's ask.
#[derive(Debug, Clone)]
pub enum AskReply {
    Permission {
        allow: bool,
        message: Option<String>,
    },
    Answers(QuestionAnswers),
}

impl AskReply {
    pub fn answers_question(&self) -> bool {
        matches!(self, AskReply::Answers(_))
    }
}

/// What `reply_as` found: it took the ask, or the ask is gone or of the other kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskTaken {
    Answered,
    NotPending,
    OtherKind,
}

#[derive(Debug, Default)]
pub struct KillFlag(AtomicU8);

impl KillFlag {
    pub fn mark_killed(&self) -> bool {
        self.set(KILL_USER)
    }

    pub fn mark_detached(&self) -> bool {
        self.set(KILL_DETACH)
    }

    pub fn outcome(&self) -> Option<ExitOutcome> {
        match self.0.load(Ordering::SeqCst) {
            KILL_USER => Some(ExitOutcome::Killed),
            KILL_DETACH => Some(ExitOutcome::Detached),
            _ => None,
        }
    }

    fn set(&self, kind: u8) -> bool {
        self.0
            .compare_exchange(KILL_NONE, kind, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRewind {
    Done,
    // WHY: only a relaunch settles what a harness that lost some turns, or never answered, holds.
    Partly,
}

#[derive(Debug, Clone, Default)]
pub struct OwedCut {
    pub held: Vec<PriorTurns>,
    pub kept: usize,
}

impl OwedCut {
    pub(crate) fn held_messages(&self, messages: usize) -> bool {
        self.held.iter().any(|held| held.messages == messages)
    }
}

pub(crate) fn rewind_unsupported() -> CoreError {
    CoreError::OutputParse {
        program: "agent".into(),
        detail: "conversation rewind is not supported by this harness".into(),
    }
}

pub(crate) fn echoed_id(echo: &SessionEvent) -> Option<String> {
    match echo {
        SessionEvent::UserMessage {
            client_message_id, ..
        } => client_message_id.clone(),
        _ => None,
    }
}

/// Hands a message the harness never took in back to its sender, who resends it after the turn.
pub(crate) fn declined_message(echo: &SessionEvent) -> Option<SessionEvent> {
    let SessionEvent::UserMessage {
        client_message_id: Some(id),
        ..
    } = echo
    else {
        return None;
    };
    Some(declined(id))
}

pub(crate) fn declined(client_message_id: &str) -> SessionEvent {
    SessionEvent::CommandLifecycle {
        command_uuid: client_message_id.to_string(),
        state: "cancelled".into(),
        cause: None,
    }
}

pub(crate) fn withdrawn(client_message_id: &str) -> SessionEvent {
    SessionEvent::CommandLifecycle {
        command_uuid: client_message_id.to_string(),
        state: WITHDRAWN.into(),
        cause: None,
    }
}

pub(crate) fn read_message(client_message_id: String) -> SessionEvent {
    SessionEvent::CommandLifecycle {
        command_uuid: client_message_id,
        state: "started".into(),
        cause: None,
    }
}

/// The cumulative usage a driver has parsed so far: its process's, or Codex's thread's.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageSoFar {
    pub cost_usd: Option<f64>,
    pub thread_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPrompt {
    pub client_message_id: Option<String>,
}

pub type ContextReply = Pin<Box<dyn Future<Output = Option<ContextBreakdown>> + Send + Sync>>;

pub trait AgentDriver: Send + Sync {
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent>;

    /// Sent mid-turn, the harness takes it in at its next step and the echo
    /// lands then; one it cannot take comes back as a `cancelled` lifecycle.
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()>;

    /// Withdraws a message waiting for the harness's next step; false once it was taken in.
    fn cancel_queued_message<'a>(
        &'a self,
        _client_message_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    fn set_model(&self, _model: Option<String>) {}

    fn set_effort(&self, _effort: Option<String>) {}

    fn set_collab_mode(&self, _mode: Option<CollabMode>) {}

    fn set_permission_mode<'a>(
        &'a self,
        _mode: PermissionMode,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(std::future::ready(Err(CoreError::OutputParse {
            program: "agent".into(),
            detail: "this harness cannot change permission mode without a restart".into(),
        })))
    }

    /// The collaboration mode the harness last confirmed (codex only): the
    /// ADR-0007 tripwire for a plan mode it silently ignored.
    fn observed_collab_mode(&self) -> Option<String> {
        None
    }

    /// A goal seeds its spend baseline from this at each send.
    fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar::default()
    }

    /// The `--max-budget-usd` the process was launched with (claude only).
    fn budget_cap(&self) -> Option<f64> {
        None
    }

    fn provider_settings_outdated(&self) -> bool {
        false
    }

    fn lead_write_roots(&self) -> Option<&[std::path::PathBuf]> {
        None
    }

    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()>;

    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()>;

    /// Replies only to an ask still pending and of `reply`'s kind, naming `by` on its resolution.
    fn reply_as(&self, _request_id: &str, _reply: AskReply, _by: ClientRef) -> Result<AskTaken> {
        Ok(AskTaken::NotPending)
    }

    /// Request ids of the permission asks and questions the harness still waits on; `None` when not tracked.
    fn pending_requests(&self) -> Option<Vec<String>> {
        None
    }

    /// The `metadata.source` a pending question named; `None` when it named none or isn't pending.
    fn question_source(&self, _request_id: &str) -> Option<String> {
        None
    }

    fn interrupt(&self) -> Result<()>;

    fn stay_stopped(&self) -> Result<()> {
        Ok(())
    }

    // WHY: agy can carry a stopped prompt out later, so a Stop is stored with the ones it left open.
    fn open_prompts(&self) -> Vec<OpenPrompt> {
        Vec::new()
    }

    fn decline_unread(&self) -> Vec<SessionEvent> {
        Vec::new()
    }

    fn waiting(&self) -> Vec<String> {
        Vec::new()
    }

    fn unread_on_show(&self) -> Vec<String> {
        Vec::new()
    }

    // WHY: a message can wait unread in claude's stdin, so its echo is no proof that it was read.
    fn tells_reads(&self) -> bool {
        false
    }

    // WHY: claude opens each turn with an `Init`; every other driver sends one as it starts, with no turn.
    fn has_silent_turn(&self, _after_init: bool) -> bool {
        false
    }

    fn reports_context(&self) -> bool {
        false
    }

    fn context_usage(&self) -> Option<ContextReply> {
        None
    }

    // WHY: a launch can owe the harness a cut that it turns out it cannot make.
    fn rewound(&self) -> bool {
        true
    }

    fn rewind_to_ordinal<'a>(
        &'a self,
        _ordinal: usize,
    ) -> Pin<Box<dyn Future<Output = Result<LiveRewind>> + Send + 'a>> {
        Box::pin(async { Err(rewind_unsupported()) })
    }

    fn set_remote_control<'a>(
        &'a self,
        _enabled: bool,
        _name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async {
            Err(CoreError::OutputParse {
                program: "agent".into(),
                detail: "this harness has no Remote Control".into(),
            })
        })
    }

    fn send_next_step(&self, message: Message<'_>) -> Result<()>;

    fn send_now(&self, message: Message<'_>) -> Result<()>;

    fn send_waiting_now(&self) -> Result<()>;

    fn kill(&self);

    fn kill_detached(&self);

    fn pid(&self) -> Option<u32>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    Queued,
    NextStep,
    Now,
}

impl Pace {
    pub fn is_person(self) -> bool {
        self != Self::Queued
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Message<'a> {
    pub text: &'a str,
    pub prompt_name: Option<&'a str>,
    pub client_message_id: Option<&'a str>,
}

impl AgentDriver for ClaudeDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send_user_turn(text, stage, prompt_name, client_message_id)
    }
    fn cancel_queued_message<'a>(
        &'a self,
        client_message_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(self.cancel_queued_message(client_message_id))
    }
    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.respond_permission(request_id, allow, message)
    }
    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        self.answer_question(request_id, answers)
    }
    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        self.reply_as(request_id, reply, by)
    }
    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(self.pending_requests())
    }
    fn question_source(&self, request_id: &str) -> Option<String> {
        self.question_source(request_id)
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn stay_stopped(&self) -> Result<()> {
        self.stay_stopped()
    }
    fn tells_reads(&self) -> bool {
        true
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn unread_on_show(&self) -> Vec<String> {
        self.unread_on_show()
    }
    fn has_silent_turn(&self, after_init: bool) -> bool {
        after_init
    }
    fn reports_context(&self) -> bool {
        self.reports_context()
    }
    fn context_usage(&self) -> Option<ContextReply> {
        self.context_usage()
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn budget_cap(&self) -> Option<f64> {
        self.budget_cap()
    }
    fn set_permission_mode<'a>(
        &'a self,
        mode: PermissionMode,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(std::future::ready(self.set_permission_mode(mode)))
    }
    fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        self.send_next_step(message)
    }
    fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_now(message)
    }
    fn send_waiting_now(&self) -> Result<()> {
        self.send_waiting_now()
    }
    fn rewind_to_ordinal<'a>(
        &'a self,
        ordinal: usize,
    ) -> Pin<Box<dyn Future<Output = Result<LiveRewind>> + Send + 'a>> {
        Box::pin(self.rewind_to_ordinal(ordinal))
    }
    fn set_remote_control<'a>(
        &'a self,
        enabled: bool,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(self.set_remote_control(enabled, name))
    }
    fn kill(&self) {
        self.kill()
    }
    fn kill_detached(&self) {
        self.kill_detached()
    }
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
}

impl AgentDriver for CodexDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn observed_collab_mode(&self) -> Option<String> {
        self.observed_collab_mode()
    }
    fn lead_write_roots(&self) -> Option<&[std::path::PathBuf]> {
        self.lead_write_roots()
    }
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send_user_turn(text, stage, prompt_name, client_message_id)
    }
    fn cancel_queued_message<'a>(
        &'a self,
        client_message_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(async move { Ok(self.cancel_queued_message(client_message_id)) })
    }
    fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        self.send_next_step(message)
    }
    fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_now(message)
    }
    fn send_waiting_now(&self) -> Result<()> {
        self.send_waiting_now()
    }
    fn set_model(&self, model: Option<String>) {
        self.set_model(model)
    }
    fn set_effort(&self, effort: Option<String>) {
        self.set_effort(effort)
    }
    fn set_collab_mode(&self, mode: Option<CollabMode>) {
        self.set_collab_mode(mode)
    }
    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.respond_permission(request_id, allow, message)
    }
    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        self.answer_question(request_id, answers)
    }
    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        self.reply_as(request_id, reply, by)
    }
    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(self.pending_requests())
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn has_silent_turn(&self, _after_init: bool) -> bool {
        self.has_silent_turn()
    }
    fn rewind_to_ordinal<'a>(
        &'a self,
        ordinal: usize,
    ) -> Pin<Box<dyn Future<Output = Result<LiveRewind>> + Send + 'a>> {
        Box::pin(self.rewind_to_ordinal(ordinal))
    }
    fn kill(&self) {
        self.kill()
    }
    fn kill_detached(&self) {
        self.kill_detached()
    }
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
}

impl AgentDriver for AgyDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send_user_turn(text, stage, prompt_name, client_message_id, false)
    }
    fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        let Message {
            text,
            prompt_name,
            client_message_id,
        } = message;
        self.send_user_turn(text, None, prompt_name, client_message_id, true)
    }
    // WHY: no send now for agy yet; its mid-turn prompt joins the running turn.
    fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_next_step(message)
    }
    fn send_waiting_now(&self) -> Result<()> {
        Ok(())
    }
    fn set_model(&self, model: Option<String>) {
        self.set_model(model)
    }
    fn set_effort(&self, effort: Option<String>) {
        self.set_effort(effort)
    }
    fn set_permission_mode<'a>(
        &'a self,
        mode: PermissionMode,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(std::future::ready(self.set_permission_mode(mode)))
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.respond_permission(request_id, allow, message)
    }
    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        self.answer_question(request_id, answers)
    }
    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        self.reply_as(request_id, reply, by)
    }
    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(self.pending_requests())
    }
    fn question_source(&self, request_id: &str) -> Option<String> {
        self.question_source(request_id)
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn open_prompts(&self) -> Vec<OpenPrompt> {
        self.open_prompts()
    }
    fn decline_unread(&self) -> Vec<SessionEvent> {
        self.decline_unread()
    }
    fn set_remote_control<'a>(
        &'a self,
        _enabled: bool,
        _name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async {
            Err(CoreError::OutputParse {
                program: Harness::Antigravity.as_str().into(),
                detail: remote_control_unavailable_detail(Harness::Antigravity),
            })
        })
    }
    fn kill(&self) {
        self.kill()
    }
    fn kill_detached(&self) {
        self.kill_detached()
    }
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadRemoteControl {
    Supported,
    ShownUnavailable,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadSignIn {
    InAppFlow,
    TerminalCommand(&'static str),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadSupport {
    pub min_version: Option<[u64; 3]>,
    pub remote_control: LeadRemoteControl,
    pub sign_in: LeadSignIn,
    pub prompt_notes: Option<&'static str>,
    pub has_dynamic_models: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadGuardConfig {
    pub checkout: PathBuf,
    #[serde(default)]
    pub protected_roots: Vec<PathBuf>,
}

pub type ShellCheck = fn(&str, &mut dyn FnMut(&str, &[&str]) -> Option<String>) -> Option<String>;

pub type LeadAskCheck = fn(
    Harness,
    &LeadGuardConfig,
    Option<&LeadWriteScope>,
    &str,
    Option<&serde_json::Value>,
    &Path,
) -> Option<String>;

pub trait LeadGuardContext {
    fn checkout(&self) -> &std::path::Path;
    fn names_protected_root(&self, command: &str) -> bool;
    fn may_edit(&self, resolved: &std::path::Path, is_symlink_target: bool) -> bool;
    fn may_edit_artifact(
        &self,
        resolved: &std::path::Path,
        artifact_dir: Option<&std::path::Path>,
    ) -> bool;
    fn resolve_path(&self, cwd: &std::path::Path, raw: &str) -> Option<std::path::PathBuf>;
    fn shell_refusal(&self, cwd: &std::path::Path, command: &str) -> Option<String>;
    fn format_refusal(&self, what: &str) -> String;
    fn unreadable_reason(&self) -> &'static str;
}

pub trait StructuredLeadGuard: Sync {
    fn evaluate(&self, ctx: &dyn LeadGuardContext, payload: &serde_json::Value) -> Option<String>;
    fn answer(&self, refusal: Option<&str>) -> String;
    fn watchdog(&self) -> Option<(std::time::Duration, String)>;
}

pub const fn lead_support(harness: Harness) -> LeadSupport {
    match harness {
        Harness::Claude => crate::claude::lead::lead_support(),
        Harness::Codex => crate::codex::lead::lead_support(),
        Harness::Antigravity => crate::antigravity::lead::lead_support(),
        Harness::Opencode => crate::opencode::lead::lead_support(),
    }
}

pub fn remote_control_unavailable_detail(harness: Harness) -> String {
    format!(
        "{} can't share a chat that runs inside Hyprlayer yet.",
        harness.display_name()
    )
}

pub const fn binary_kind(harness: Harness) -> crate::process::binaries::BinaryKind {
    use crate::process::binaries::BinaryKind;
    match harness {
        Harness::Claude => BinaryKind::Claude,
        Harness::Codex => BinaryKind::Codex,
        Harness::Antigravity => BinaryKind::Antigravity,
        Harness::Opencode => BinaryKind::OpenCode,
    }
}

pub fn provider_model_defaults(
    harness: Harness,
    own: crate::settings::LeadModelSettings,
    providers: &crate::settings::ProviderSettings,
) -> crate::settings::LeadModelSettings {
    let (model, effort) = match harness {
        Harness::Codex => (
            providers.codex.preferred_model(),
            providers.codex.default_effort.clone(),
        ),
        Harness::Antigravity => (
            providers.antigravity.preferred_model(),
            providers.antigravity.default_effort.clone(),
        ),
        Harness::Claude | Harness::Opencode => (None, None),
    };
    crate::settings::LeadModelSettings {
        model: own.model.or(model),
        effort: own.effort.or(effort),
    }
}

pub fn lead_guard(harness: Harness) -> Option<&'static dyn StructuredLeadGuard> {
    match harness {
        Harness::Antigravity => Some(crate::antigravity::lead_guard::GUARD),
        Harness::Claude | Harness::Codex | Harness::Opencode => None,
    }
}

pub const fn lead_too_old_code(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "lead_codex_guard",
        Harness::Claude | Harness::Antigravity | Harness::Opencode => "binary_too_old",
    }
}

pub fn check_lead_version(harness: Harness, found: Option<[u64; 3]>) -> Result<()> {
    let Some(min) = lead_support(harness).min_version else {
        return Ok(());
    };
    if found.is_some_and(|v| v >= min) {
        return Ok(());
    }
    let dotted = |[major, minor, patch]: [u64; 3]| format!("{major}.{minor}.{patch}");
    Err(CoreError::LeadTooOld {
        harness,
        found: found.map(dotted),
        min: dotted(min),
    })
}

pub fn permission_change_in_place(
    harness: Harness,
    is_lead: bool,
    stage: Stage,
    from: PermissionMode,
    to: PermissionMode,
) -> bool {
    match harness {
        Harness::Claude => true,
        Harness::Antigravity => {
            if is_lead {
                !AgyPosture::for_lead(from).needs_relaunch(AgyPosture::for_lead(to))
            } else {
                !AgyPosture::for_stage(stage, from).needs_relaunch(AgyPosture::for_stage(stage, to))
            }
        }
        Harness::Codex | Harness::Opencode => false,
    }
}

pub fn limit_support(
    harness: Harness,
    limit: crate::agent_protections::AgentLimit<'_>,
) -> crate::agent_protections::LimitSupport {
    match harness {
        Harness::Claude => crate::claude::limits::limit_support(limit),
        Harness::Codex => crate::codex::limits::limit_support(limit),
        Harness::Opencode => crate::opencode::permissions::limit_support(limit),
        Harness::Antigravity => crate::antigravity::limits::limit_support(limit),
    }
}
