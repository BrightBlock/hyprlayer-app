use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyprlayer_models::{PermissionMode, Stage};
use serde_json::Value;

use crate::agent::{LeadGuardConfig, OwedCut, ShellCheck};
use crate::agents::AgentRule;
use crate::error::{CoreError, Result};

use super::driver::{LeadAskEvaluator, SpawnConfig};
use super::guard::{
    AgyGuardPolicy, AgyPosture, AgyStageGuard, antigravity_settings_paths, write_lead_guard_dir,
    write_plugin_dir, write_stage_guard_dir,
};
use super::stop_note::Debt;

pub type LeadAskFactory = Box<dyn FnOnce(LeadGuardConfig) -> LeadAskEvaluator + Send>;

pub fn missing_lead_guard_ctl() -> CoreError {
    CoreError::OutputParse {
        program: "antigravity".into(),
        detail: "Antigravity Lead guard requires the hyprlayer-server binary".into(),
    }
}

pub enum LaunchKind {
    Lead {
        ctl: PathBuf,
        scratch: (String, PathBuf),
        ask: LeadAskFactory,
        system_prompt: Option<String>,
    },
    Chat {
        base_posture: AgyPosture,
        report_only: bool,
        thoughts_roots: Vec<PathBuf>,
        ctl: Option<PathBuf>,
        shell_check: Option<ShellCheck>,
        allowed_tools: Option<Vec<String>>,
        disallowed_tools: Vec<String>,
        rules: Vec<AgentRule>,
        allowed_delegates: Option<Vec<String>>,
        denied_delegates: Vec<String>,
        append_system_prompt: Option<String>,
    },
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
}

struct LeadLaunch {
    ctl: PathBuf,
    scratch: (String, PathBuf),
    ask: LeadAskFactory,
    system_prompt: Option<String>,
}

struct ChatLaunch {
    base_posture: AgyPosture,
    report_only: bool,
    thoughts_roots: Vec<PathBuf>,
    ctl: Option<PathBuf>,
    shell_check: Option<ShellCheck>,
    allowed_tools: Option<Vec<String>>,
    disallowed_tools: Vec<String>,
    rules: Vec<AgentRule>,
    allowed_delegates: Option<Vec<String>>,
    denied_delegates: Vec<String>,
    append_system_prompt: Option<String>,
}

struct LaunchEnv<'a> {
    session_id: &'a str,
    project_path: &'a Path,
    permission_mode: PermissionMode,
    plugin_dir: Option<&'a Path>,
    launch_dir: PathBuf,
    add_dirs: &'a mut Vec<PathBuf>,
    env: &'a mut Vec<(String, String)>,
}

fn prepare_lead_launch(ctx: LaunchEnv<'_>, lead: LeadLaunch) -> Result<LaunchParts> {
    let (env_key, scratch) = lead.scratch;
    ctx.add_dirs.push(scratch.clone());
    ctx.env
        .push((env_key, scratch.to_string_lossy().into_owned()));
    let posture = AgyPosture::for_lead(ctx.permission_mode);
    let lead_guard_config = LeadGuardConfig {
        checkout: ctx.project_path.to_path_buf(),
        protected_roots: vec![ctx.launch_dir.clone()],
    };
    let launch_dir = match write_lead_guard_dir(
        &ctx.launch_dir,
        &lead.ctl,
        &lead_guard_config,
        ctx.plugin_dir,
    ) {
        Ok(agy_dir) => {
            ctx.add_dirs.push(agy_dir);
            Some(ctx.launch_dir)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&ctx.launch_dir);
            return Err(e);
        }
    };
    Ok(LaunchParts {
        posture,
        guard_policy: AgyGuardPolicy::default(),
        shell_check: None,
        launch_dir,
        lead_ask: Some((lead.ask)(lead_guard_config)),
        append_system_prompt: None,
        lead_system_prompt: lead.system_prompt,
    })
}

fn prepare_chat_launch(ctx: LaunchEnv<'_>, chat: ChatLaunch) -> Result<LaunchParts> {
    let mut guard_policy = AgyGuardPolicy {
        stage_guard: chat.base_posture.stage_guard(),
        dont_ask: chat.base_posture.dont_ask,
        report_only: chat.report_only,
        thoughts_roots: chat.thoughts_roots,
        protected_roots: Vec::new(),
        allowed_tools: chat.allowed_tools,
        disallowed_tools: chat.disallowed_tools,
        rules: chat.rules,
        allowed_delegates: chat.allowed_delegates,
        denied_delegates: chat.denied_delegates,
    };
    let posture = chat
        .base_posture
        .with_tool_guard(guard_policy.has_tool_restrictions());
    let launch_dir = if posture.needs_hook() {
        let guard_detail = if posture.stage_guard() != AgyStageGuard::None || posture.dont_ask {
            "Antigravity stage guard requires the hyprlayer-server binary"
        } else {
            "Antigravity agent tool guard requires the hyprlayer-server binary"
        };
        let ctl = chat.ctl.ok_or_else(|| CoreError::OutputParse {
            program: "antigravity".into(),
            detail: guard_detail.into(),
        })?;
        guard_policy.protected_roots.push(ctx.launch_dir.clone());
        match write_stage_guard_dir(&ctx.launch_dir, &ctl, &guard_policy, ctx.plugin_dir) {
            Ok(agy_dir) => {
                ctx.add_dirs.push(agy_dir);
                Some(ctx.launch_dir)
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&ctx.launch_dir);
                return Err(e);
            }
        }
    } else if let Some(plugin_dir) = ctx.plugin_dir {
        match write_plugin_dir(&ctx.launch_dir, plugin_dir) {
            Ok(agy_dir) => {
                ctx.add_dirs.push(agy_dir);
                Some(ctx.launch_dir)
            }
            Err(e) => {
                tracing::warn!(
                    "antigravity session {} launches without plugin dir: {e}",
                    ctx.session_id
                );
                let _ = std::fs::remove_dir_all(&ctx.launch_dir);
                None
            }
        }
    } else {
        None
    };
    Ok(LaunchParts {
        posture,
        guard_policy,
        shell_check: chat.shell_check,
        launch_dir,
        lead_ask: None,
        append_system_prompt: chat.append_system_prompt,
        lead_system_prompt: None,
    })
}

fn prepare_launch(ctx: LaunchEnv<'_>, kind: LaunchKind) -> Result<LaunchParts> {
    match kind {
        LaunchKind::Lead {
            ctl,
            scratch,
            ask,
            system_prompt,
        } => prepare_lead_launch(
            ctx,
            LeadLaunch {
                ctl,
                scratch,
                ask,
                system_prompt,
            },
        ),
        LaunchKind::Chat {
            base_posture,
            report_only,
            thoughts_roots,
            ctl,
            shell_check,
            allowed_tools,
            disallowed_tools,
            rules,
            allowed_delegates,
            denied_delegates,
            append_system_prompt,
        } => prepare_chat_launch(
            ctx,
            ChatLaunch {
                base_posture,
                report_only,
                thoughts_roots,
                ctl,
                shell_check,
                allowed_tools,
                disallowed_tools,
                rules,
                allowed_delegates,
                denied_delegates,
                append_system_prompt,
            },
        ),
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
        mut add_dirs,
        mut env,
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
    let ctx = LaunchEnv {
        session_id: &session_id,
        project_path: &project_path,
        permission_mode,
        plugin_dir: plugin_dir.as_deref(),
        launch_dir,
        add_dirs: &mut add_dirs,
        env: &mut env,
    };
    let parts = prepare_launch(ctx, kind)?;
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
