use std::path::PathBuf;
use std::sync::Arc;

use hyprlayer_models::{PermissionMode, Stage};
use serde_json::Value;

use crate::agent::OwedCut;
use crate::agents::AgentRule;
use crate::error::{CoreError, Result};

use super::driver::{LeadAskEvaluator, SpawnConfig};
use super::guard::{
    AgyGuardPolicy, AgyLeadGuardConfig, AgyPosture, AgyStageGuard, ShellCheck,
    antigravity_settings_paths, write_lead_guard_dir, write_plugin_dir, write_stage_guard_dir,
};
use super::stop_note::Debt;

pub type LeadAskFactory = Box<dyn FnOnce(AgyLeadGuardConfig) -> LeadAskEvaluator + Send>;
pub type LaunchDirFactory = Box<dyn FnOnce() -> PathBuf + Send>;

pub struct LaunchInputs {
    pub agy_bin: PathBuf,
    pub session_id: String,
    pub cwd: PathBuf,
    pub project_path: PathBuf,
    pub home_dir: PathBuf,
    pub stage: Stage,
    pub permission_mode: PermissionMode,
    pub base_posture: AgyPosture,
    pub lead: bool,
    pub report_only: bool,
    pub thoughts_roots: Vec<PathBuf>,
    pub add_dirs: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
    pub ctl_bin: Option<PathBuf>,
    pub plugin_dir: Option<PathBuf>,
    pub make_launch_dir: LaunchDirFactory,
    pub lead_scratch: Option<(String, PathBuf)>,
    pub lead_ask_factory: Option<LeadAskFactory>,
    pub shell_check: Option<ShellCheck>,
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
    pub rules: Vec<AgentRule>,
    pub allowed_delegates: Option<Vec<String>>,
    pub denied_delegates: Vec<String>,
    pub append_system_prompt: Option<String>,
    pub lead_system_prompt: Option<String>,
    pub mcp_servers: Vec<Value>,
    pub resume: Option<String>,
    pub prior_thread_tokens: u64,
    pub owed: Debt,
    pub owed_cut: Option<OwedCut>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub on_title: Option<Arc<dyn Fn(String) + Send + Sync>>,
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

fn prepare_lead_launch(
    inputs: &mut LaunchInputs,
    make_launch_dir: LaunchDirFactory,
) -> Result<LaunchParts> {
    let ctl = inputs
        .ctl_bin
        .take()
        .ok_or_else(|| CoreError::OutputParse {
            program: "antigravity".into(),
            detail: "Antigravity Lead guard requires the hyprlayer-server binary".into(),
        })?;
    if let Some((env_key, scratch)) = inputs.lead_scratch.take() {
        inputs.add_dirs.push(scratch.clone());
        inputs
            .env
            .push((env_key, scratch.to_string_lossy().into_owned()));
    }
    let posture = AgyPosture::for_lead(inputs.permission_mode);
    let dir = make_launch_dir();
    let lead_guard_config = AgyLeadGuardConfig {
        checkout: inputs.project_path.clone(),
        protected_roots: vec![dir.clone()],
    };
    let launch_dir =
        match write_lead_guard_dir(&dir, &ctl, &lead_guard_config, inputs.plugin_dir.as_deref()) {
            Ok(agy_dir) => {
                inputs.add_dirs.push(agy_dir);
                Some(dir)
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        };
    Ok(LaunchParts {
        posture,
        guard_policy: AgyGuardPolicy::default(),
        shell_check: None,
        launch_dir,
        lead_ask: inputs
            .lead_ask_factory
            .take()
            .map(|factory| factory(lead_guard_config)),
        append_system_prompt: None,
        lead_system_prompt: inputs.lead_system_prompt.take(),
    })
}

fn prepare_chat_launch(
    inputs: &mut LaunchInputs,
    make_launch_dir: LaunchDirFactory,
) -> Result<LaunchParts> {
    let mut guard_policy = AgyGuardPolicy {
        stage_guard: inputs.base_posture.stage_guard(),
        dont_ask: inputs.base_posture.dont_ask,
        report_only: inputs.report_only,
        thoughts_roots: std::mem::take(&mut inputs.thoughts_roots),
        protected_roots: Vec::new(),
        allowed_tools: inputs.allowed_tools.take(),
        disallowed_tools: std::mem::take(&mut inputs.disallowed_tools),
        rules: std::mem::take(&mut inputs.rules),
        allowed_delegates: inputs.allowed_delegates.take(),
        denied_delegates: std::mem::take(&mut inputs.denied_delegates),
    };
    let posture = inputs
        .base_posture
        .with_tool_guard(guard_policy.has_tool_restrictions());
    let launch_dir = if posture.needs_hook() {
        let guard_detail = if posture.stage_guard() != AgyStageGuard::None || posture.dont_ask {
            "Antigravity stage guard requires the hyprlayer-server binary"
        } else {
            "Antigravity agent tool guard requires the hyprlayer-server binary"
        };
        let ctl = inputs
            .ctl_bin
            .take()
            .ok_or_else(|| CoreError::OutputParse {
                program: "antigravity".into(),
                detail: guard_detail.into(),
            })?;
        let dir = make_launch_dir();
        guard_policy.protected_roots.push(dir.clone());
        match write_stage_guard_dir(&dir, &ctl, &guard_policy, inputs.plugin_dir.as_deref()) {
            Ok(agy_dir) => {
                inputs.add_dirs.push(agy_dir);
                Some(dir)
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        }
    } else if let Some(plugin_dir) = inputs.plugin_dir.as_deref() {
        let dir = make_launch_dir();
        match write_plugin_dir(&dir, plugin_dir) {
            Ok(agy_dir) => {
                inputs.add_dirs.push(agy_dir);
                Some(dir)
            }
            Err(e) => {
                tracing::warn!(
                    "antigravity session {} launches without plugin dir: {e}",
                    inputs.session_id
                );
                let _ = std::fs::remove_dir_all(&dir);
                None
            }
        }
    } else {
        None
    };
    Ok(LaunchParts {
        posture,
        guard_policy,
        shell_check: inputs.shell_check,
        launch_dir,
        lead_ask: None,
        append_system_prompt: inputs.append_system_prompt.take(),
        lead_system_prompt: None,
    })
}

pub fn build_spawn_config(mut inputs: LaunchInputs) -> Result<SpawnConfig> {
    let make_launch_dir = std::mem::replace(&mut inputs.make_launch_dir, Box::new(PathBuf::new));
    let parts = if inputs.lead {
        prepare_lead_launch(&mut inputs, make_launch_dir)?
    } else {
        prepare_chat_launch(&mut inputs, make_launch_dir)?
    };
    let agy_settings_paths =
        antigravity_settings_paths(&inputs.home_dir, Some(&inputs.project_path), &inputs.cwd);
    Ok(SpawnConfig {
        agy_bin: inputs.agy_bin,
        cwd: inputs.cwd,
        stage: inputs.stage,
        permission_mode: inputs.permission_mode,
        posture: parts.posture,
        policy: parts.guard_policy,
        shell_check: parts.shell_check,
        agy_settings_paths,
        prior_thread_tokens: inputs.prior_thread_tokens,
        owed: inputs.owed,
        add_dirs: inputs.add_dirs,
        mcp_servers: inputs.mcp_servers,
        resume: inputs.resume,
        owed_cut: inputs.owed_cut,
        model: inputs.model,
        effort: inputs.effort,
        append_system_prompt: parts.append_system_prompt,
        lead_system_prompt: parts.lead_system_prompt,
        lead_ask: parts.lead_ask,
        env: inputs.env,
        launch_dir: parts.launch_dir,
        on_title: inputs.on_title,
        created_session_id: None,
    })
}
