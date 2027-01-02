use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};

use hyprlayer_models::ContextBreakdown;
use hyprlayer_models::agent::{Harness, PermissionMode};
use hyprlayer_models::session::{
    ClientRef, ExitOutcome, PriorTurns, QuestionAnswers, SessionEvent, WITHDRAWN,
};
use tokio::sync::broadcast;

use crate::error::{CoreError, Result};

const KILL_NONE: u8 = 0;
const KILL_USER: u8 = 1;
const KILL_DETACH: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollabMode {
    Plan,
    Default,
}

impl CollabMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CollabMode::Plan => "plan",
            CollabMode::Default => "default",
        }
    }
}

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

pub fn remote_control_unavailable_detail(harness: Harness) -> String {
    format!(
        "{} can't share a chat that runs inside Hyprlayer yet.",
        harness.display_name()
    )
}

pub trait AgentDriver: Send + Sync {
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent>;

    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()>;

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

    fn observed_collab_mode(&self) -> Option<String> {
        None
    }

    fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar::default()
    }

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

    fn reply_as(&self, _request_id: &str, _reply: AskReply, _by: ClientRef) -> Result<AskTaken> {
        Ok(AskTaken::NotPending)
    }

    fn pending_requests(&self) -> Option<Vec<String>> {
        None
    }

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
