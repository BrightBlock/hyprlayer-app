use std::ffi::OsString;
use std::path::Path;

use hyprlayer_models::{PermissionMode, Stage};

use crate::agent_protections::{AgentLaunch, AgentLimitConfig};
use crate::error::{CoreError, Result};

use super::runtime::{OpenCodeServer, OpenCodeSessionOpts};
use super::support::{SUPPORT, opencode_model_is_supported};

pub struct AgentOptsInputs<'a> {
    pub limits: &'a AgentLimitConfig,
    pub home_dir: &'a Path,
    pub cwd: &'a Path,
    pub stage: Stage,
    pub permission_mode: PermissionMode,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub system_prompt: Option<String>,
}

pub fn check_model_vendor(model: Option<&str>) -> Result<()> {
    if model.is_some_and(|model| !opencode_model_is_supported(model)) {
        return Err(CoreError::OpencodeProviderUnsupported);
    }
    Ok(())
}

pub async fn check_server_model(server: &OpenCodeServer, model: Option<&str>) -> Result<()> {
    if let Some(model) = model
        && server.knows_model(model).await == Some(false)
    {
        return Err(CoreError::OpencodeModelUnavailable {
            model: model.to_string(),
        });
    }
    Ok(())
}

pub fn session_opts(
    agent: Option<AgentOptsInputs<'_>>,
    env_var: impl Fn(&str) -> Option<OsString>,
) -> OpenCodeSessionOpts {
    let Some(agent) = agent else {
        return OpenCodeSessionOpts::default();
    };
    let normalized_effort = agent
        .effort
        .and_then(|effort| (SUPPORT.effort)(effort, agent.model));
    OpenCodeSessionOpts::from_agent_limits(
        AgentLaunch {
            limits: agent.limits,
            home_dir: agent.home_dir,
            cwd: agent.cwd,
            stage: agent.stage,
            permission_mode: agent.permission_mode,
            effort: normalized_effort,
            system_prompt: agent.system_prompt,
        },
        env_var,
    )
}
