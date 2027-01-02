use std::path::Path;
use std::sync::Arc;

use crate::agent::{AgentDriver, Started};
use crate::capability::OpencodePolicy;
use crate::chat_agent::normalize_effort;
use crate::error::{CoreError, Result};
use crate::opencode::runtime::{OpenCodeDriver, OpenCodeSessionOpts};
use crate::opencode::support::opencode_model_is_supported;
use crate::runtime::HyprlayerRuntime;

use super::Launcher;

pub(super) async fn check_model(runtime: &HyprlayerRuntime, model_id: &str) -> Result<()> {
    if !opencode_model_is_supported(model_id) {
        return Err(CoreError::OpencodeProviderUnsupported);
    }
    if let Some(server) = runtime.providers().opencode_server_if_running().await
        && server.knows_model(model_id).await == Some(false)
    {
        return Err(CoreError::OpencodeModelUnavailable {
            model: model_id.to_string(),
        });
    }
    Ok(())
}

pub(super) async fn start(launch: Launcher<'_>, policy: OpencodePolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let model = launch.params.model.clone();
    let effort = launch.params.effort.clone();
    let permission_mode = policy.permission_mode;

    if model
        .as_deref()
        .is_some_and(|model| !opencode_model_is_supported(model))
    {
        return Err(CoreError::OpencodeProviderUnsupported);
    }
    let server = runtime.providers().opencode_server().await?;
    if let Some(model) = model.as_deref()
        && server.knows_model(model).await == Some(false)
    {
        return Err(CoreError::OpencodeModelUnavailable {
            model: model.to_string(),
        });
    }
    if launch.missing_resume_id() {
        tracing::warn!(
            "opencode session {} has no recorded OpenCode session; starting a new one",
            session.id
        );
    }
    let session_opts = launch
        .chat_agent
        .map(|snap| {
            let limits = snap.limit_config();
            let normalized_effort = effort
                .as_deref()
                .and_then(|e| normalize_effort(e, session.harness, model.as_deref()));
            OpenCodeSessionOpts::from_agent_limits(
                crate::agent_protections::AgentLaunch {
                    limits: &limits,
                    home_dir: &runtime.environment.home_dir,
                    cwd: Path::new(&session.cwd),
                    stage: session.stage,
                    permission_mode,
                    effort: normalized_effort,
                    system_prompt: snap.system_prompt_appendix(false),
                },
                |key| {
                    runtime
                        .environment
                        .var(key)
                        .map(std::ffi::OsStr::to_os_string)
                },
            )
        })
        .unwrap_or_default();
    let owed_cut = launch.conversation.owed_cut();
    let (driver, rx) = OpenCodeDriver::spawn(
        server,
        &session.cwd,
        model,
        launch.conversation.id(),
        owed_cut.as_ref(),
        session_opts,
        crate::skills::local_skill_names,
    )
    .await
    .map_err(|detail| CoreError::Opencode { detail })?;
    Ok(Started {
        driver: driver as Arc<dyn AgentDriver>,
        events: rx,
        mode: None,
        watch: None,
    })
}
