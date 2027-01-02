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

pub fn build_spawn_config(inputs: LaunchInputs) -> Result<SpawnConfig> {
    let LaunchInputs {
        agy_bin,
        session_id,
        cwd,
        project_path,
        home_dir,
        stage,
        permission_mode,
        base_posture,
        lead,
        report_only,
        thoughts_roots,
        mut add_dirs,
        mut env,
        ctl_bin,
        plugin_dir,
        make_launch_dir,
        lead_scratch,
        lead_ask_factory,
        shell_check,
        allowed_tools,
        disallowed_tools,
        rules,
        allowed_delegates,
        denied_delegates,
        append_system_prompt,
        lead_system_prompt,
        mcp_servers,
        resume,
        prior_thread_tokens,
        owed,
        owed_cut,
        model,
        effort,
        on_title,
    } = inputs;

    let parts = if lead {
        let ctl = ctl_bin.ok_or_else(|| CoreError::OutputParse {
            program: "antigravity".into(),
            detail: "Antigravity Lead guard requires the hyprlayer-server binary".into(),
        })?;
        if let Some((env_key, scratch)) = lead_scratch {
            add_dirs.push(scratch.clone());
            env.push((env_key, scratch.to_string_lossy().into_owned()));
        }
        let posture = AgyPosture::for_lead(permission_mode);
        let dir = make_launch_dir();
        let lead_guard_config = AgyLeadGuardConfig {
            checkout: project_path.clone(),
            protected_roots: vec![dir.clone()],
        };
        let launch_dir =
            match write_lead_guard_dir(&dir, &ctl, &lead_guard_config, plugin_dir.as_deref()) {
                Ok(agy_dir) => {
                    add_dirs.push(agy_dir);
                    Some(dir)
                }
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(e);
                }
            };
        let lead_ask = lead_ask_factory.map(|factory| factory(lead_guard_config));
        LaunchParts {
            posture,
            guard_policy: AgyGuardPolicy::default(),
            shell_check: None,
            launch_dir,
            lead_ask,
            append_system_prompt: None,
            lead_system_prompt,
        }
    } else {
        let mut guard_policy = AgyGuardPolicy {
            stage_guard: base_posture.stage_guard(),
            dont_ask: base_posture.dont_ask,
            report_only,
            thoughts_roots,
            protected_roots: Vec::new(),
            allowed_tools,
            disallowed_tools,
            rules,
            allowed_delegates,
            denied_delegates,
        };
        let posture = base_posture.with_tool_guard(guard_policy.has_tool_restrictions());
        let launch_dir = if posture.needs_hook() {
            let guard_detail = if posture.stage_guard() != AgyStageGuard::None || posture.dont_ask {
                "Antigravity stage guard requires the hyprlayer-server binary"
            } else {
                "Antigravity agent tool guard requires the hyprlayer-server binary"
            };
            let ctl = ctl_bin.ok_or_else(|| CoreError::OutputParse {
                program: "antigravity".into(),
                detail: guard_detail.into(),
            })?;
            let dir = make_launch_dir();
            guard_policy.protected_roots.push(dir.clone());
            match write_stage_guard_dir(&dir, &ctl, &guard_policy, plugin_dir.as_deref()) {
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
            let dir = make_launch_dir();
            match write_plugin_dir(&dir, &plugin_dir) {
                Ok(agy_dir) => {
                    add_dirs.push(agy_dir);
                    Some(dir)
                }
                Err(e) => {
                    tracing::warn!(
                        "antigravity session {session_id} launches without plugin dir: {e}"
                    );
                    let _ = std::fs::remove_dir_all(&dir);
                    None
                }
            }
        } else {
            None
        };
        LaunchParts {
            posture,
            guard_policy,
            shell_check,
            launch_dir,
            lead_ask: None,
            append_system_prompt,
            lead_system_prompt: None,
        }
    };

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
