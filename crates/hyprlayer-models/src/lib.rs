//! Dependency-light serialized contracts shared by `hyprlayer-core` and its
//! shells (ADR-0008).
//!
//! Every type here is supported API, re-exported at the crate root and reached
//! by core consumers as `hyprlayer_core::models`. `serde` is the only
//! dependency.

pub mod agent;
pub mod agent_control;
pub mod goal;
#[macro_use]
pub mod lead_threads;
pub mod merge_line;
pub mod project;
pub mod release;
pub mod review;
pub mod runtime;
pub mod script;
pub mod session;
pub mod skill;
pub mod swap;
pub mod terminal;
pub mod watch;
pub mod workstream;

pub use agent::{
    AgentProtectionKind, BudgetUnit, Harness, LinkedBy, PermissionMode, Stage, Withdraw,
};
pub use agent_control::{
    ActionCount, ActionKind, AgentCaller, AgentControlLevel, AgentSignal, AgentStatusReport,
    AgentTask, AgentWhoami, Asking, ClaudeWorktreeAnswer, ClaudeWorktreeEvent, HostStats,
    LeadLaunch, LeadMemoryRequest, LeadQueueItem, LeadQueueState, LeadSend, LeadView,
    LeadWriteScope, MessageDelivery, NoticeAbout, PendingPrompt, PermissionDecision, PlanStep,
    PrWakeUntil, PromptAnswer, PromptOption, PtyAgent, PtyAgentContext, PtyAgentState,
    PtyAgentStatus, PtyControlOutcome, RevealTarget, ScreenAsk, ScreenPrompt, SpawnPtyAgentRequest,
    SpawnSessionRequest, SpawnedAgent, TOOL_TARGET_CHARS, UiRequest, WaitOutcome, WaitUntil, Wake,
    WakeCondition,
};
pub use goal::{
    Goal, GoalBrief, GoalCheck, GoalCheckKind, GoalCheckOutcome, GoalCheckResult, GoalDetail,
    GoalEndReason, GoalIteration, GoalIterationNote, GoalLimits, GoalPauseReason, GoalSource,
    GoalSpec, GoalStatus, GoalStep,
};
pub use lead_threads::{
    LEAD_UNATTENDED_MAX, LeadEvent, LeadHandover, LeadHandoverState, LeadHandoverUpdate,
    LeadMessage, LeadMessageDraft, LeadMessageKind, LeadMessageReceipt, LeadMessageState,
    LeadParty, LeadPeer, LeadReview, LeadReviewDecision, LeadReviewReason, LeadRisk, LeadThread,
    LeadThreadBrief,
};
pub use merge_line::{
    MergeApproval, MergeBlock, MergeEntry, MergeEntryState, MergeGroup, MergeHold,
    MergeJoinPreview, MergeLine, MergeLineState, MergeParty, MergePlace, MergePlaces, MergeRefusal,
    MergeStop,
};
pub use project::{
    CreateStep, ProjectGlyph, ProjectIcon, ProjectRecord, ProjectSource, StepStatus, TileColor,
};
pub use release::ReleaseNotes;
pub use review::{
    FileChangeKind, ReviewCommentState, ReviewNoteKind, ReviewSide, ReviewStatus, ReviewVerdict,
};
pub use runtime::{DocStateChange, RuntimeEvent, ThoughtsIndexUpdateKind};
pub use script::{RunPhase, ScriptKind, ScriptRuntime, ScriptStatus};
pub use session::{
    ClientRef, CommandCause, ContextBreakdown, ContextItem, ContextKind, ContextRow, CutBy,
    ExitOutcome, LeadCodexSignIn, LogCursor, PermissionModeOrigin, Question, QuestionAnswers,
    QuestionOption, RelaunchReason, RevisedTurn, RewindReach, Session, SessionAgentHelpers,
    SessionContext, SessionEvent, SessionGlance, SessionLogEntry, SessionOrigin, SessionRev,
    SessionState, SessionStreamItem, SessionTurns, TaskProgress, TurnKind, TurnStatus,
};
pub use skill::{SkillScope, SkillSourceKind, SkillTarget};
pub use swap::idle_for_swap;
pub use terminal::{
    PtyFirstPrompt, PtyLaunchSession, PtyLaunched, Rgb, TerminalEvent, TerminalTheme,
};
pub use watch::{
    WATCH_FORMAT, WatchClickTarget, WatchDown, WatchFeedItem, WatchHeadline, WatchLine, WatchNeed,
    WatchNeedKind, WatchProject, WatchQueue, WatchQueueFront, WatchQueueState, WatchReady,
    WatchRollup, WatchRun, WatchServer, WatchServerState, WatchSnapshot, WatchStatsDisplay,
    WatchTargetKind,
};
pub use workstream::{
    ArchiveReport, ChildWorkstream, MergeMethod, Workstream, WorkstreamDoc, WorkstreamStatus,
    WorktreeMode,
};
