use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::{Harness, PermissionMode, Stage};
use crate::session::{Session, TaskProgress};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentControlLevel {
    Off,
    Read,
    Full,
}

impl AgentControlLevel {
    pub fn try_parse(s: &str) -> Option<AgentControlLevel> {
        match s {
            "off" => Some(AgentControlLevel::Off),
            "read" => Some(AgentControlLevel::Read),
            "full" => Some(AgentControlLevel::Full),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> AgentControlLevel {
        AgentControlLevel::try_parse(s).unwrap_or(AgentControlLevel::Read)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AgentControlLevel::Off => "off",
            AgentControlLevel::Read => "read",
            AgentControlLevel::Full => "full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadLaunch {
    pub harness: Harness,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<PermissionMode>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeadSend {
    pub text: String,
    pub docs: Vec<String>,
    pub prompt_name: Option<String>,
    pub client_message_id: Option<String>,
    pub launch: Option<LeadLaunch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadView {
    pub project_path: String,
    #[serde(default)]
    pub harness: Harness,
    pub workstream_id: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_harness: Option<Harness>,
    /// Earlier Lead sessions whose messages now go to `session_id`.
    #[serde(default)]
    pub replaced: Vec<String>,
    pub driving: Vec<String>,
    pub live_children: u32,
    pub project_rules: Option<String>,
    pub remote_control: bool,
    pub remote_control_url: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeadQueueState {
    Queued,
    Running,
    Done,
}

impl LeadQueueState {
    pub fn try_parse(s: &str) -> Option<LeadQueueState> {
        match s {
            "queued" => Some(LeadQueueState::Queued),
            "running" => Some(LeadQueueState::Running),
            "done" => Some(LeadQueueState::Done),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> LeadQueueState {
        LeadQueueState::try_parse(s).unwrap_or(LeadQueueState::Queued)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LeadQueueState::Queued => "queued",
            LeadQueueState::Running => "running",
            LeadQueueState::Done => "done",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadQueueItem {
    pub id: String,
    pub project_path: String,
    pub title: String,
    pub summary: String,
    pub state: LeadQueueState,
    pub workstream_id: Option<String>,
    pub position: u32,
    pub created_at: f64,
    #[serde(default)]
    pub handover_id: Option<String>,
    #[serde(default)]
    pub asked_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostStats {
    pub load: Option<[f64; 3]>,
    pub cpus: u32,
    pub memory_used: f64,
    pub memory_total: f64,
    pub swap_used: f64,
    pub swap_total: f64,
    /// Overall usage since the previous refresh; `None` until a second refresh.
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    /// Oldest first, one sample per 3 s.
    #[serde(default)]
    pub cpu_history: Option<Vec<f32>>,
    /// `None` where free memory does not leave file cache as the remainder (macOS).
    #[serde(default)]
    pub memory_free: Option<f64>,
}

/// The agent a control call speaks for: a composer session or a PTY terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentCaller {
    Session { session_id: String },
    Terminal { terminal_id: String },
}

impl AgentCaller {
    pub fn id(&self) -> &str {
        match self {
            AgentCaller::Session { session_id } => session_id,
            AgentCaller::Terminal { terminal_id } => terminal_id,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            AgentCaller::Session { session_id } => Some(session_id),
            AgentCaller::Terminal { .. } => None,
        }
    }
}

/// A hooked PTY agent's state, folded from its hook signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyAgentState {
    Starting,
    Working,
    AwaitingPermission,
    AwaitingQuestion,
    Idle,
    Exited,
}

impl PtyAgentState {
    pub fn try_parse(s: &str) -> Option<PtyAgentState> {
        match s {
            "starting" => Some(PtyAgentState::Starting),
            "working" => Some(PtyAgentState::Working),
            "awaiting_permission" => Some(PtyAgentState::AwaitingPermission),
            "awaiting_question" => Some(PtyAgentState::AwaitingQuestion),
            "idle" => Some(PtyAgentState::Idle),
            "exited" => Some(PtyAgentState::Exited),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> PtyAgentState {
        PtyAgentState::try_parse(s).unwrap_or(PtyAgentState::Idle)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PtyAgentState::Starting => "starting",
            PtyAgentState::Working => "working",
            PtyAgentState::AwaitingPermission => "awaiting_permission",
            PtyAgentState::AwaitingQuestion => "awaiting_question",
            PtyAgentState::Idle => "idle",
            PtyAgentState::Exited => "exited",
        }
    }
}

/// How much of a tool call's target an agent's activity line keeps.
pub const TOOL_TARGET_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Command,
    Read,
    Search,
    List,
    Mcp,
    Edit,
    Write,
    Skill,
    Agent,
    Message,
    // WHY: a newer server may name a kind this client doesn't know.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionCount {
    pub kind: ActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub count: u32,
}

/// A server-launched PTY agent whose engine reports through hooks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyAgent {
    pub terminal_id: String,
    pub workstream_id: String,
    pub engine_id: String,
    pub state: PtyAgentState,
    pub provider_session_id: Option<String>,
    pub activity: Option<String>,
    // WHY: absent beside an `activity` means the server predates it; empty means nothing to count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<ActionCount>>,
    pub last_reply: Option<String>,
    /// True when `last_reply` belongs to an earlier turn because a newer turn has started.
    #[serde(default)]
    pub last_reply_stale: bool,
    /// The agent that launched it; desktops adopt these in a background tab.
    #[serde(default)]
    pub spawned_by: Option<AgentCaller>,
    /// Whether it reports its state, by hooks or a watched screen. Unhooked entries are listed only
    /// when an agent spawned them; their state is never folded.
    #[serde(default = "listed_hooked")]
    pub hooked: bool,
    /// Generated from its first prompt; set once.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: PtyAgentStatus,
    /// Epoch ms the running turn started, through its asks; `None` between turns. A server that
    /// predates it never sends it.
    #[serde(default)]
    pub turn_started_at: Option<f64>,
    /// Its task list's progress, read from its transcript or rollout; `None` until it keeps one.
    /// A server that predates it never sends it.
    #[serde(default)]
    pub tasks: Option<TaskProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
}

/// What a hooked PTY agent's own CLI last reported about its settings; never an app-side estimate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyAgentStatus {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The CLI's own mode key (`default`, `acceptEdits`, `plan`, `auto`, `bypassPermissions`…), which `PermissionMode` doesn't cover.
    pub permission_mode: Option<String>,
    /// codex's Plan collaboration mode, which sits beside its permissions.
    pub planning: bool,
    pub context: Option<PtyAgentContext>,
    /// Whether a desktop's status bar can change these by driving the agent's TUI or app-server;
    /// not whether an agent can control it.
    pub controllable: bool,
}

/// A model change from the bar: applied in the running TUI, or unconfirmed while idle, so the desktop relaunches with `--resume` and `--model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PtyControlOutcome {
    Applied,
    Relaunch,
}

/// Context use as the CLI reported it; `None` on the agent until it reports any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyAgentContext {
    pub tokens: u32,
    pub window: u32,
    /// claude's own rounded `used_percentage`; codex reports none.
    pub percent: Option<u32>,
}

/// One statusLine run: model, effort, context, and (for Antigravity) conversation id and cycle mode.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentStatusReport {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context: Option<PtyAgentContext>,
    pub session_id: Option<String>,
    pub permission_mode: Option<String>,
}

/// A server that predates `hooked` listed hooked agents only.
fn listed_hooked() -> bool {
    true
}

/// A background task an agent started that has not finished yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTask {
    pub id: String,
    pub label: String,
}

/// One step of a codex `update_plan` call, as its hook payload carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub step: String,
    pub status: String,
}

/// One hook call's payload, already trimmed by the `hook` face.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSignal {
    pub event: String,
    pub session_id: Option<String>,
    pub source: Option<String>,
    /// `SessionEnd`'s reason, or the error that ended a `StopFailure` turn.
    pub reason: Option<String>,
    pub tool_name: Option<String>,
    pub tool_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    // WHY: classed from the whole input, which `tool_target` cuts.
    pub action: Option<ActionCount>,
    pub notification_type: Option<String>,
    pub last_assistant_message: Option<String>,
    pub turn_id: Option<String>,
    /// `UserPromptSubmit`'s prompt, cut to 2 KiB: the tab title's source.
    pub prompt: Option<String>,
    pub permission_mode: Option<String>,
    pub effort: Option<String>,
    pub model: Option<String>,
    /// `PostModelSwitch`'s new model.
    pub to_model: Option<String>,
    /// codex's rollout file, which holds the effort and token counts no hook carries.
    pub transcript_path: Option<String>,
    /// A write tool's targets, absolute, uncut: `tool_target` is cut for display.
    pub written_paths: Vec<String>,
    /// A background task started by this tool call (e.g. claude `Bash` or `Monitor`).
    pub task_started: Option<AgentTask>,
    /// A background task explicitly stopped by this tool call (e.g. claude `TaskStop`).
    pub task_stopped: Option<String>,
    /// Pending background tasks read from the harness transcript at `Stop`.
    pub pending_tasks: Option<Vec<AgentTask>>,
    /// The whole plan a codex `update_plan` call set, replacing any before it.
    pub plan: Option<Vec<PlanStep>>,
}

/// A claude worktree hook, which the server answers rather than folds into its agent's state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all_fields = "camelCase")]
pub enum ClaudeWorktreeEvent {
    Create {
        name: String,
        cwd: String,
        session_id: Option<String>,
    },
    Remove {
        worktree_path: String,
    },
    SubagentStop {
        agent_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDecision {
    pub allow: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClaudeWorktreeAnswer {
    /// Hyprlayer's workstream holds the worktree at this path.
    Path(String),
    /// Not hyprlayer's: the hook does what claude would have done with no hook installed.
    Fallback,
}

/// What `announce_agent` tells an agent about itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWhoami {
    pub caller: AgentCaller,
    pub workstream_id: String,
    pub project_path: String,
    pub level: AgentControlLevel,
    pub permission_mode: Option<PermissionMode>,
    pub depth: u32,
    pub parent: Option<AgentCaller>,
    pub report_only: bool,
    #[serde(default)]
    pub lead: bool,
}

/// Where a Lead's tools may write, as its guard reads it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LeadWriteScope {
    /// Its scratch folder and the worktrees it created and still owns.
    pub writable: Vec<PathBuf>,
    /// The project's other worktrees.
    pub protected: Vec<PathBuf>,
    pub scratch: PathBuf,
    /// The project's claude memory folder, which claude's file tools write.
    pub memory_dir: PathBuf,
}

/// One operation on the project memory a Lead shares across engines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase")]
pub enum LeadMemoryRequest {
    List,
    Read { name: String },
    Write { name: String, content: String },
    Rename { name: String, new_name: String },
    Delete { name: String },
}

/// WHY: `Notify`'s own `session_id` and `terminal_id` silence a desktop already showing that agent; this never does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NoticeAbout {
    Session {
        session_id: String,
    },
    Terminal {
        terminal_id: String,
    },
    Review {
        message_id: String,
    },
    MergeQueue {
        project_path: String,
    },
    // WHY: a newer server may emit a click target this reader does not know yet.
    #[serde(other)]
    Unknown,
}

/// WHY: set only on a notice of an agent's ask, which only the desktop driving it hears while that one is connected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asking {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

impl From<&AgentCaller> for NoticeAbout {
    fn from(agent: &AgentCaller) -> Self {
        match agent.clone() {
            AgentCaller::Session { session_id } => Self::Session { session_id },
            AgentCaller::Terminal { terminal_id } => Self::Terminal { terminal_id },
        }
    }
}

/// An agent's ask of every attached desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UiRequest {
    OpenSessionTab {
        workstream_id: String,
        session_id: String,
        focus: bool,
        // The mode the child launched in, so the tab never relaunches it above that.
        #[serde(default)]
        permission_mode: Option<PermissionMode>,
        // The model and effort the child launched with, so its tab's bar shows them.
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    OpenTerminalTab {
        workstream_id: String,
        terminal_id: String,
        engine_id: String,
        provider_session_id: Option<String>,
        bypass: bool,
    },
    Notify {
        workstream_id: String,
        title: String,
        body: String,
        // The session it is about; a desktop already streaming that session notifies on its own.
        #[serde(default)]
        session_id: Option<String>,
        // The PTY agent it is about; a desktop whose tab binds that terminal notifies on its own.
        #[serde(default)]
        terminal_id: Option<String>,
        // Raised by a project's Lead; only these reach the Lead dock.
        #[serde(default)]
        from_lead: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<NoticeAbout>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asking: Option<Asking>,
    },
    Reveal {
        workstream_id: String,
        target: RevealTarget,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RevealTarget {
    Doc { path: String },
    File { path: String },
    Diff { path: String },
}

/// What a wait on another agent stops at; each also stops at the ones after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitUntil {
    Idle,
    NeedsYou,
    Exited,
}

impl WaitUntil {
    pub fn try_parse(s: &str) -> Option<WaitUntil> {
        match s {
            "idle" => Some(WaitUntil::Idle),
            "needs_you" => Some(WaitUntil::NeedsYou),
            "exited" => Some(WaitUntil::Exited),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> WaitUntil {
        WaitUntil::try_parse(s).unwrap_or(WaitUntil::Idle)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WaitUntil::Idle => "idle",
            WaitUntil::NeedsYou => "needs_you",
            WaitUntil::Exited => "exited",
        }
    }
}

/// Where a wait left its target; `state` is `idle`, `needs_you`, `exited` or `working`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitOutcome {
    pub state: String,
    pub last_reply: Option<String>,
    /// True when `last_reply` belongs to an earlier turn because a newer turn is in progress.
    #[serde(default)]
    pub last_reply_stale: bool,
    pub stalled: bool,
    pub timed_out: bool,
}

/// An agent's ask for a new composer session; unset fields follow the caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnSessionRequest {
    pub workstream_id: String,
    #[serde(default)]
    pub stage: Option<Stage>,
    pub prompt: String,
    #[serde(default)]
    pub harness: Option<Harness>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub attached_docs: Vec<String>,
    #[serde(default)]
    pub title: Option<String>,
}

/// What an agent's spawn started: a composer session, or a PTY agent where app actions open.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SpawnedAgent {
    Session { session: Session },
    Pty { agent: PtyAgent },
}

/// An agent's ask for a PTY agent; `bypass` only from a bypass caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnPtyAgentRequest {
    pub workstream_id: String,
    pub engine_id: String,
    #[serde(default)]
    pub stage: Option<Stage>,
    #[serde(default)]
    pub attached_docs: Vec<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub bypass: bool,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum WakeCondition {
    After {
        secs: u32,
    },
    At {
        unix_secs: u64,
    },
    /// The branch's tip on the remote moves from where it was when the wait began.
    Ref {
        branch: String,
        #[serde(default)]
        remote: Option<String>,
    },
    Pr {
        workstream_id: String,
        until: PrWakeUntil,
    },
    Session {
        session_id: String,
        until: WaitUntil,
    },
    Terminal {
        terminal_id: String,
        until: WaitUntil,
    },
    /// Any other agent in the caller's project reaching `until` from a state before it.
    AnyAgent {
        until: WaitUntil,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrWakeUntil {
    Opened,
    Merged,
    /// Merged counts too.
    Closed,
    ChecksDone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wake {
    pub id: String,
    pub condition: WakeCondition,
    pub deadline_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageDelivery {
    Sent,
    /// Mid-turn, a slash command or what follows one waits for the agent's next idle.
    Queued,
    /// The running turn was stopped, and the message is the agent's next turn.
    Interrupted,
}

/// An ask a spawned composer session is waiting on, as its spawner reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PendingPrompt {
    Permission {
        request_id: String,
        tool: String,
        input: String,
    },
    Question {
        request_id: String,
        questions: Vec<crate::session::Question>,
    },
}

/// A PTY agent's prompt as its screen draws it; `prompt_id` names this exact prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenPrompt {
    pub kind: ScreenAsk,
    pub prompt_id: String,
    pub tool: Option<String>,
    pub text: String,
    pub options: Vec<PromptOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenAsk {
    Permission,
    Question,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptOption {
    pub number: u32,
    pub label: String,
}

/// A spawner's answer: a composer permission ask by request id, or a PTY prompt by the id it read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PromptAnswer {
    Permission {
        session_id: String,
        request_id: String,
        allow: bool,
        message: Option<String>,
    },
    Screen {
        terminal_id: String,
        prompt_id: String,
        option: u32,
    },
}
