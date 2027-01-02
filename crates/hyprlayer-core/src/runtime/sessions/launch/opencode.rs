use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;

use crate::agent::{AgentDriver, Started};
use crate::capability::OpencodePolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::error::{CoreError, Result};
use crate::opencode::launch::{
    AgentOptsInputs, check_model_vendor, check_server_model, session_opts,
};
use crate::opencode::runtime::OpenCodeDriver;
use crate::runtime::HyprlayerRuntime;

use super::Launcher;

pub(super) async fn check_model(runtime: &HyprlayerRuntime, model_id: &str) -> Result<()> {
    check_model_vendor(Some(model_id))?;
    if let Some(server) = runtime.providers().opencode_server_if_running().await {
        check_server_model(&server, Some(model_id)).await?;
    }
    Ok(())
}

pub(super) async fn start(launch: Launcher<'_>, policy: OpencodePolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let model = launch.params.model.clone();
    let effort = launch.params.effort.clone();
    let permission_mode = policy.permission_mode;

    check_model_vendor(model.as_deref())?;
    let server = runtime.providers().opencode_server().await?;
    check_server_model(&server, model.as_deref()).await?;
    if launch.missing_resume_id() {
        tracing::warn!(
            "opencode session {} has no recorded OpenCode session; starting a new one",
            session.id
        );
    }
    let limits = launch.chat_agent.map(ChatAgentSnapshot::limit_config);
    let opts = session_opts(
        launch
            .chat_agent
            .zip(limits.as_ref())
            .map(|(snap, limits)| AgentOptsInputs {
                limits,
                home_dir: &runtime.environment.home_dir,
                cwd: Path::new(&session.cwd),
                stage: session.stage,
                permission_mode,
                model: model.as_deref(),
                effort: effort.as_deref(),
                system_prompt: snap.system_prompt_appendix(false),
            }),
        |key| runtime.environment.var(key).map(OsStr::to_os_string),
    );
    let owed_cut = launch.conversation.owed_cut();
    let (driver, rx) = OpenCodeDriver::spawn(
        server,
        &session.cwd,
        model,
        launch.conversation.id(),
        owed_cut.as_ref(),
        opts,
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
