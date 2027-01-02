use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyprlayer_models::{PermissionMode, Stage};
use serde_json::Value;

use crate::agent_protections::AgentLimitConfig;
use crate::contract::driver::OwedCut;
use crate::contract::support::{LeadGuardConfig, ShellCheck};
use crate::error::{CoreError, Result};
use crate::pipeline;

use super::driver::{LeadAskEvaluator, SpawnConfig};
use super::guard::{
    AgyGuardPolicy, AgyPosture, AgyStageGuard, antigravity_settings_paths, write_lead_guard_dir,
    write_plugin_dir, write_stage_guard_dir,
};
use super::limits::tool_restrictions;
use super::stop_note::Debt;

pub type LeadAskFactory = Box<dyn FnOnce(LeadGuardConfig) -> LeadAskEvaluator + Send>;

pub fn missing_lead_guard_ctl() -> CoreError {
    CoreError::OutputParse {
        program: "antigravity".into(),
        detail: "Antigravity Lead guard requires the hyprlayer-server binary".into(),
    }
}

pub struct LeadLaunch {
    pub ctl: PathBuf,
    pub scratch: (String, PathBuf),
    pub ask: LeadAskFactory,
    pub system_prompt: Option<String>,
}

pub struct ChatAgentInputs {
    pub limits: AgentLimitConfig,
    pub denied_delegates: Vec<String>,
    pub system_prompt: Option<String>,
}

pub struct ChatLaunch {
    pub workstream_id: String,
    pub base_posture: AgyPosture,
    pub report_only: bool,
    pub review_notes: bool,
    pub ctl: Option<PathBuf>,
    pub shell_check: Option<ShellCheck>,
    pub agent: Option<ChatAgentInputs>,
}

pub enum LaunchKind {
    Lead(LeadLaunch),
    Chat(ChatLaunch),
}

pub struct LaunchInputs {
    pub agy_bin: PathBuf,
    pub session_id: String,
    pub cwd: PathBuf,
    pub project_path: PathBuf,
    pub home_dir: PathBuf,
    pub stage: Stage,
    pub permission_mode: PermissionMode,
    pub add_dirs: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
    pub plugin_dir: Option<PathBuf>,
    pub launch_dir: PathBuf,
    pub mcp_servers: Vec<Value>,
    pub resume: Option<String>,
    pub prior_thread_tokens: u64,
    pub owed: Debt,
    pub owed_cut: Option<OwedCut>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub on_title: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub kind: LaunchKind,
}

struct LaunchParts {
    posture: AgyPosture,
    guard_policy: AgyGuardPolicy,
    shell_check: Option<ShellCheck>,
    launch_dir: Option<PathBuf>,
    lead_ask: Option<LeadAskEvaluator>,
    append_system_prompt: Option<String>,
    lead_system_prompt: Option<String>,
    extra_add_dirs: Vec<PathBuf>,
    extra_env: Vec<(String, String)>,
}

struct LaunchContext<'a> {
    session_id: &'a str,
    project_path: &'a Path,
    permission_mode: PermissionMode,
    plugin_dir: Option<&'a Path>,
    launch_dir: PathBuf,
    add_dirs: &'a [PathBuf],
}

fn prepare_lead_launch(ctx: LaunchContext<'_>, lead: LeadLaunch) -> Result<LaunchParts> {
    let (env_key, scratch) = lead.scratch;
    let extra_env = vec![(env_key, scratch.to_string_lossy().into_owned())];
    let posture = AgyPosture::for_lead(ctx.permission_mode);
    let lead_guard_config = LeadGuardConfig {
        checkout: ctx.project_path.to_path_buf(),
        protected_roots: vec![ctx.launch_dir.clone()],
    };
    let agy_dir = match write_lead_guard_dir(
        &ctx.launch_dir,
        &lead.ctl,
        &lead_guard_config,
        ctx.plugin_dir,
    ) {
        Ok(agy_dir) => agy_dir,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&ctx.launch_dir);
            return Err(e);
        }
    };
    Ok(LaunchParts {
        posture,
        guard_policy: AgyGuardPolicy::default(),
        shell_check: None,
        launch_dir: Some(ctx.launch_dir),
        lead_ask: Some((lead.ask)(lead_guard_config)),
        append_system_prompt: None,
        lead_system_prompt: lead.system_prompt,
        extra_add_dirs: vec![scratch, agy_dir],
        extra_env,
    })
}

fn chat_guard_policy(chat: &ChatLaunch, thoughts_roots: Vec<PathBuf>) -> AgyGuardPolicy {
    let (allowed_tools, disallowed_tools) = chat
        .agent
        .as_ref()
        .map(|agent| tool_restrictions(&agent.limits))
        .unwrap_or((None, Vec::new()));
    AgyGuardPolicy {
        stage_guard: chat.base_posture.stage_guard(),
        dont_ask: chat.base_posture.dont_ask,
        report_only: chat.report_only,
        thoughts_roots,
        protected_roots: Vec::new(),
        allowed_tools,
        disallowed_tools,
        rules: chat
            .agent
            .as_ref()
            .map(|agent| agent.limits.rules.clone())
            .unwrap_or_default(),
        allowed_delegates: chat
            .agent
            .as_ref()
            .and_then(|agent| agent.limits.resolved_delegates.clone()),
        denied_delegates: chat
            .agent
            .as_ref()
            .map(|agent| agent.denied_delegates.clone())
            .unwrap_or_default(),
    }
}

fn combine_prompt_sections(first: Option<String>, second: Option<String>) -> Option<String> {
    let sections: Vec<String> = [first, second].into_iter().flatten().collect();
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

fn prepare_chat_launch(ctx: LaunchContext<'_>, chat: ChatLaunch) -> Result<LaunchParts> {
    let base_policy = chat_guard_policy(&chat, ctx.add_dirs.to_vec());
    let posture = chat
        .base_posture
        .with_tool_guard(base_policy.has_tool_restrictions());
    let guard_policy = AgyGuardPolicy {
        protected_roots: posture
            .needs_hook()
            .then(|| ctx.launch_dir.clone())
            .into_iter()
            .collect(),
        ..base_policy
    };
    let (launch_dir, extra_add_dir) =
        write_chat_launch_dir(&ctx, posture, &guard_policy, chat.ctl)?;
    let base_prompt = chat
        .review_notes
        .then(|| pipeline::review_notes_instruction(&chat.workstream_id));
    let agent_prompt = chat.agent.and_then(|agent| agent.system_prompt);
    Ok(LaunchParts {
        posture,
        guard_policy,
        shell_check: chat.shell_check,
        launch_dir,
        lead_ask: None,
        append_system_prompt: combine_prompt_sections(base_prompt, agent_prompt),
        lead_system_prompt: None,
        extra_add_dirs: extra_add_dir.into_iter().collect(),
        extra_env: Vec::new(),
    })
}

fn write_chat_launch_dir(
    ctx: &LaunchContext<'_>,
    posture: AgyPosture,
    guard_policy: &AgyGuardPolicy,
    ctl: Option<PathBuf>,
) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    if posture.needs_hook() {
        let guard_detail = if posture.stage_guard() != AgyStageGuard::None || posture.dont_ask {
            "Antigravity stage guard requires the hyprlayer-server binary"
        } else {
            "Antigravity agent tool guard requires the hyprlayer-server binary"
        };
        let ctl = ctl.ok_or_else(|| CoreError::OutputParse {
            program: "antigravity".into(),
            detail: guard_detail.into(),
        })?;
        match write_stage_guard_dir(&ctx.launch_dir, &ctl, guard_policy, ctx.plugin_dir) {
            Ok(agy_dir) => Ok((Some(ctx.launch_dir.clone()), Some(agy_dir))),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&ctx.launch_dir);
                Err(e)
            }
        }
    } else if let Some(plugin_dir) = ctx.plugin_dir {
        match write_plugin_dir(&ctx.launch_dir, plugin_dir) {
            Ok(agy_dir) => Ok((Some(ctx.launch_dir.clone()), Some(agy_dir))),
            Err(e) => {
                tracing::warn!(
                    "antigravity session {} launches without plugin dir: {e}",
                    ctx.session_id
                );
                let _ = std::fs::remove_dir_all(&ctx.launch_dir);
                Ok((None, None))
            }
        }
    } else {
        Ok((None, None))
    }
}

pub fn build_spawn_config(inputs: LaunchInputs) -> Result<SpawnConfig> {
    let LaunchInputs {
        agy_bin,
        session_id,
        cwd,
        project_path,
        home_dir,
        stage,
        permission_mode,
        add_dirs,
        env,
        plugin_dir,
        launch_dir,
        mcp_servers,
        resume,
        prior_thread_tokens,
        owed,
        owed_cut,
        model,
        effort,
        on_title,
        kind,
    } = inputs;
    let ctx = LaunchContext {
        session_id: &session_id,
        project_path: &project_path,
        permission_mode,
        plugin_dir: plugin_dir.as_deref(),
        launch_dir,
        add_dirs: &add_dirs,
    };
    let parts = match kind {
        LaunchKind::Lead(lead) => prepare_lead_launch(ctx, lead)?,
        LaunchKind::Chat(chat) => prepare_chat_launch(ctx, chat)?,
    };
    let add_dirs = add_dirs.into_iter().chain(parts.extra_add_dirs).collect();
    let env = env.into_iter().chain(parts.extra_env).collect();
    let agy_settings_paths = antigravity_settings_paths(&home_dir, Some(&project_path), &cwd);
    Ok(SpawnConfig {
        agy_bin,
        cwd,
        stage,
        permission_mode,
        posture: parts.posture,
        policy: parts.guard_policy,
        shell_check: parts.shell_check,
        agy_settings_paths,
        prior_thread_tokens,
        owed,
        add_dirs,
        mcp_servers,
        resume,
        owed_cut,
        model,
        effort,
        append_system_prompt: parts.append_system_prompt,
        lead_system_prompt: parts.lead_system_prompt,
        lead_ask: parts.lead_ask,
        env,
        launch_dir: parts.launch_dir,
        on_title,
        created_session_id: None,
    })
}
