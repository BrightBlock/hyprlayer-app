use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::{Harness, PermissionMode, SessionEvent, Stage};
use serde_json::{Map, Value, json};

use crate::agent_protections::{AgentLimitConfig, ProtectionPolicy, resolve_confined_paths};
use crate::contract::driver::AgentDriver;
use crate::contract::launch::{ControlLink, Conversation, Started};
use crate::error::{CoreError, Result};
use crate::mcp_tools::{AGENT_ENV, MCP_SERVER, all_mcp_tools};
use crate::pipeline::{self, SessionAgent};
use crate::process::{sh_quote, sh_quoted_ctl};

use super::driver::{self as claude_driver, ClaudeDriver, Leftover, SpawnConfig};
use super::helpers::{HelperGuardPolicy, ResolvedHelper};
use super::history::{self, Aside, Start};
use super::lead::{AUTO_COMPACT_WINDOW, MIN_LEAD_VERSION};
use super::limits;
use super::settings_check::check_claude_sandbox_settings;

const LEAD_GUARD_TIMEOUT_SECS: u32 = 5;

pub struct PreflightInputs<'a> {
    pub lead: bool,
    pub chat_policy: &'a ProtectionPolicy,
    pub claude_version: Option<[u64; 3]>,
    pub claude_config_dir: &'a Path,
    pub cwd: &'a Path,
}

pub struct ChatAgentInputs<'a> {
    pub limits: AgentLimitConfig,
    pub claude_name: String,
    pub policy: &'a ProtectionPolicy,
    pub denied_skills: &'a [String],
    pub denied_delegates: &'a [String],
    pub mcp_servers: Option<&'a Map<String, Value>>,
    pub hooks: Option<Value>,
    pub system_prompt_appendix: Option<String>,
}

pub struct LimitInputs<'a> {
    pub stage: Stage,
    pub permission_mode: PermissionMode,
    pub report_only: bool,
    pub policy_allowed_tools: Vec<String>,
    pub policy_disallowed_tools: Vec<String>,
    pub extra_allowed_tools: &'a [String],
    pub extra_disallowed_tools: &'a [String],
    pub helper_disallowed_tools: Vec<String>,
    pub thoughts_dirs: &'a [PathBuf],
    pub link: Option<&'a ControlLink>,
    pub helper_ctl: Option<&'a Path>,
    pub chat_agent: Option<ChatAgentInputs<'a>>,
    pub cwd: &'a Path,
    pub project_root: &'a Path,
    pub home_dir: &'a Path,
    pub claude_config_dir: &'a Path,
    pub env_var: &'a dyn Fn(&str) -> Option<String>,
}

#[derive(Default)]
pub struct ClaudeChatConfig {
    pub tools: Option<Vec<String>>,
    pub hooks: Option<Value>,
    pub guard_policy: Option<HelperGuardPolicy>,
    pub extra_settings: Option<Map<String, Value>>,
    pub strict_mcp_config: bool,
    pub prompt: Option<String>,
}

pub struct CheckedLimits {
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub mcp_config: Option<String>,
    pub chat: ClaudeChatConfig,
}

pub struct TranscriptAt {
    pub session_id: String,
    pub claude_config_dir: PathBuf,
    pub cwd: PathBuf,
    pub has_provider_session_id: bool,
}

pub struct TakeUp {
    pub resume: Option<String>,
    pub resume_at: Option<String>,
    pub rewound: bool,
    pub(crate) aside: Option<Aside>,
}

pub struct LaunchInputs {
    pub claude_bin: PathBuf,
    pub cwd: PathBuf,
    pub session_id: String,
    pub workstream_id: String,
    pub lead: bool,
    pub permission_mode: PermissionMode,
    pub review_notes: bool,
    pub agent: Option<SessionAgent>,
    pub checked: CheckedLimits,
    pub helper_agents: Vec<ResolvedHelper>,
    pub helper_ctl: Option<PathBuf>,
    pub add_dirs: Vec<PathBuf>,
    pub resume: Option<String>,
    pub resume_at: Option<String>,
    pub rewound: bool,
    pub max_budget_usd: Option<f64>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub chrome: bool,
    pub env: Vec<(String, String)>,
    pub claude_config_dir: PathBuf,
    pub claude_managed_settings_files: Vec<PathBuf>,
    pub home_dir: PathBuf,
    pub has_hyprlayer_mcp: bool,
    pub plugin_dir: Option<PathBuf>,
    pub launch_dir: PathBuf,
    pub claude_version: Option<[u64; 3]>,
}

pub struct Retry {
    pub resume_wait: Duration,
    pub launch_dir: PathBuf,
}

pub fn preflight(inputs: PreflightInputs<'_>) -> Result<()> {
    if inputs.lead || !inputs.chat_policy.is_empty() {
        check_hook_failure_version(inputs.lead, inputs.claude_version)?;
    }
    if inputs.chat_policy.has_sandbox() {
        check_claude_sandbox_settings(inputs.claude_config_dir, inputs.cwd, inputs.chat_policy)?;
    }
    Ok(())
}

fn check_hook_failure_version(is_lead: bool, found: Option<[u64; 3]>) -> Result<()> {
    let min = MIN_LEAD_VERSION;
    if found.is_some_and(|version| version >= min) {
        return Ok(());
    }
    let dotted = |[major, minor, patch]: [u64; 3]| format!("{major}.{minor}.{patch}");
    match is_lead {
        true => Err(CoreError::LeadTooOld {
            harness: Harness::Claude,
            found: found.map(dotted),
            min: dotted(min),
        }),
        false => Err(CoreError::BinaryTooOld {
            name: Harness::Claude.as_str().into(),
            found: found.map_or_else(|| "unknown".into(), dotted),
            min: dotted(min),
        }),
    }
}

pub fn resolve_agent(
    lead_agent: Option<SessionAgent>,
    policy_agent: Option<SessionAgent>,
    ctl: Option<&Path>,
    project_path: &str,
) -> Option<SessionAgent> {
    match lead_agent {
        Some(agent) => Some(SessionAgent {
            hooks: ctl.map(|ctl| lead_guard_hooks(ctl, project_path)),
            ..agent
        }),
        None => policy_agent,
    }
}

fn lead_guard_hooks(ctl: &Path, checkout: &str) -> Value {
    let command = format!("{} lead-guard {}", sh_quoted_ctl(ctl), sh_quote(checkout));
    json!({ "PreToolUse": [{
        "matcher": "Bash|Edit|Write|NotebookEdit",
        "hooks": [{ "type": "command", "command": command, "timeout": LEAD_GUARD_TIMEOUT_SECS, "onFailure": "block" }],
    }] })
}

fn mcp_allow_rules() -> impl Iterator<Item = String> {
    all_mcp_tools().map(|tool| format!("mcp__{MCP_SERVER}__{tool}"))
}

fn mcp_config_json(ctl: &Path, identity_env: &[(String, String)]) -> String {
    let env: Map<String, Value> = identity_env
        .iter()
        .filter(|(k, _)| k != AGENT_ENV[0])
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    json!({ "mcpServers": { MCP_SERVER: {
        "type": "stdio",
        "command": ctl.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
    } } })
    .to_string()
}

pub fn limits(inputs: LimitInputs<'_>) -> Result<CheckedLimits> {
    let confined_paths = match inputs.chat_agent.as_ref().filter(|a| a.policy.confined) {
        Some(agent) => Some(resolve_confined_paths(
            inputs.cwd,
            inputs.project_root,
            inputs.thoughts_dirs,
            inputs.home_dir,
            |key| (inputs.env_var)(key),
            &agent.limits.name,
            Harness::Claude,
        )?),
        None => None,
    };

    let base_mcp = inputs
        .link
        .map(|link| mcp_config_json(&link.ctl, &link.identity_env));
    let mcp_config = match &inputs.chat_agent {
        Some(agent) => {
            limits::merged_mcp_config(agent.policy, agent.mcp_servers, base_mcp.as_deref())
                .or(base_mcp)
        }
        None => base_mcp,
    };

    let allowed_tools: Vec<String> = inputs
        .policy_allowed_tools
        .into_iter()
        .chain(
            (!inputs.report_only)
                .then(|| pipeline::thoughts_edit_rules(inputs.stage, inputs.thoughts_dirs))
                .into_iter()
                .flatten(),
        )
        .chain(inputs.extra_allowed_tools.iter().cloned())
        .chain(
            inputs
                .link
                .is_some()
                .then(mcp_allow_rules)
                .into_iter()
                .flatten(),
        )
        .chain(
            inputs
                .chat_agent
                .as_ref()
                .into_iter()
                .flat_map(|agent| limits::mcp_allowed_tools(&agent.limits, agent.policy)),
        )
        .collect();

    // WHY: the app owns goals, so Claude sessions cannot propose native goals.
    let disallowed_tools: Vec<String> = inputs
        .policy_disallowed_tools
        .into_iter()
        .chain(inputs.helper_disallowed_tools)
        .chain(std::iter::once("ProposeGoal".to_string()))
        .chain(inputs.extra_disallowed_tools.iter().cloned())
        .chain(inputs.chat_agent.as_ref().into_iter().flat_map(|agent| {
            limits::extra_disallowed_tools(
                &agent.limits,
                agent.policy,
                agent.denied_skills,
                agent.denied_delegates,
            )
        }))
        .collect();

    let chat = match inputs.chat_agent {
        Some(agent) => build_chat_config(
            agent,
            inputs.permission_mode,
            confined_paths.as_ref(),
            inputs.claude_config_dir,
            inputs.cwd,
            inputs.helper_ctl,
        )?,
        None => ClaudeChatConfig::default(),
    };

    Ok(CheckedLimits {
        allowed_tools,
        disallowed_tools,
        mcp_config,
        chat,
    })
}

fn build_chat_config(
    agent: ChatAgentInputs<'_>,
    permission_mode: PermissionMode,
    confined_paths: Option<&crate::agent_protections::ConfinedPaths>,
    claude_config_dir: &Path,
    cwd: &Path,
    helper_ctl: Option<&Path>,
) -> Result<ClaudeChatConfig> {
    let guard_policy = limits::guard_policy(
        &agent.limits,
        agent.claude_name,
        agent.policy,
        permission_mode,
        confined_paths,
        claude_config_dir,
        cwd,
    );
    if !agent.policy.is_empty() && guard_policy.is_some() && helper_ctl.is_none() {
        return Err(CoreError::ChatAgentSandboxUnavailable {
            name: agent.limits.name,
            harness: Harness::Claude,
            detail: "the guard hook binary is unavailable".into(),
        });
    }
    Ok(ClaudeChatConfig {
        tools: limits::tools_flag(&agent.limits),
        hooks: agent.hooks,
        guard_policy,
        extra_settings: limits::sandbox_settings(
            &agent.limits.name,
            agent.policy,
            confined_paths,
            claude_config_dir,
            cwd,
        ),
        strict_mcp_config: !agent.policy.is_empty(),
        prompt: agent.system_prompt_appendix,
    })
}

pub fn take_up(conversation: &Conversation, at: &TranscriptAt) -> Result<TakeUp> {
    // WHY: claude refuses `--session-id` for an id that has a file, and `--resume` for a file
    // with no whole message in it.
    let leftover = if at.has_provider_session_id {
        Leftover::None
    } else {
        claude_driver::leftover(&at.session_id, &at.claude_config_dir, &at.cwd)
    };
    let known = match leftover {
        Leftover::Read => true,
        Leftover::None => at.has_provider_session_id,
        Leftover::Unread(file) => {
            history::set_aside(&file, "unread")?;
            false
        }
    };
    let (resume, start) = match conversation {
        Conversation::New => (false, Start::Whole { agrees: true }),
        Conversation::StartOver(rewinds) | Conversation::GoOn { rewinds, .. } => (
            true,
            claude_driver::start(&at.session_id, &at.claude_config_dir, &at.cwd, rewinds),
        ),
    };
    let aside = match start {
        Start::Fresh => Some(history::set_all_aside(
            &at.session_id,
            &at.claude_config_dir,
            &at.cwd,
        )?),
        _ => None,
    };
    let (known, resume_at, rewound) = match start {
        Start::Whole { agrees } => (known, None, agrees),
        Start::At(row) => (true, Some(row), true),
        Start::Fresh => (false, None, true),
    };
    Ok(TakeUp {
        resume: (resume && known).then(|| at.session_id.clone()),
        resume_at,
        rewound,
        aside,
    })
}

pub fn spawn_config(inputs: LaunchInputs) -> SpawnConfig {
    let base_prompt = inputs
        .review_notes
        .then(|| pipeline::review_notes_instruction(&inputs.workstream_id));
    SpawnConfig {
        claude_bin: inputs.claude_bin,
        cwd: inputs.cwd,
        session_id: inputs.session_id,
        permission_mode: inputs.permission_mode,
        allowed_tools: inputs.checked.allowed_tools,
        disallowed_tools: inputs.checked.disallowed_tools,
        tools: inputs.checked.chat.tools,
        chat_hooks: inputs.checked.chat.hooks,
        chat_guard_policy: inputs.checked.chat.guard_policy,
        extra_settings: inputs.checked.chat.extra_settings,
        strict_mcp_config: inputs.checked.chat.strict_mcp_config,
        add_dirs: inputs.add_dirs,
        resume: inputs.resume,
        resume_at: inputs.resume_at,
        rewound: inputs.rewound,
        fork: false,
        max_budget_usd: inputs.max_budget_usd,
        model: inputs.model,
        effort: inputs.effort,
        chrome: inputs.chrome,
        auto_compact_window: inputs.lead.then_some(AUTO_COMPACT_WINDOW),
        agent: inputs.agent,
        helper_agents: inputs.helper_agents,
        helper_ctl: inputs.helper_ctl,
        append_system_prompt: combine_prompt_sections(base_prompt, inputs.checked.chat.prompt),
        fresh_system_prompt: inputs.lead,
        env: inputs.env,
        claude_config_dir: Some(inputs.claude_config_dir),
        claude_managed_settings_files: inputs.claude_managed_settings_files,
        home_dir: Some(inputs.home_dir),
        mcp_config: inputs.checked.mcp_config,
        has_hyprlayer_mcp: inputs.has_hyprlayer_mcp,
        plugin_dir: inputs.plugin_dir,
        launch_dir: inputs.launch_dir,
        claude_version: inputs.claude_version,
    }
}

pub(crate) async fn start(
    config: SpawnConfig,
    aside: Option<Aside>,
    retry: Retry,
    told: impl AsyncFnOnce(SessionEvent),
) -> Result<Started> {
    let permission_mode = config.permission_mode;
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
            .took_resume_point(permission_mode, retry.resume_wait)
            .await?
    {
        let event = SessionEvent::ProtocolError {
            detail: "Claude could not drop the removed turns, so it still remembers them".into(),
            raw: driver.stderr_tail(),
        };
        told(event).await;
        (driver, rx) = ClaudeDriver::spawn(SpawnConfig {
            resume_at: None,
            rewound: false,
            launch_dir: retry.launch_dir,
            ..whole
        })?;
    }
    Ok(Started {
        driver: Arc::new(driver) as Arc<dyn AgentDriver>,
        events: rx,
        mode: Some(permission_mode),
        watch: None,
    })
}

fn combine_prompt_sections(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
