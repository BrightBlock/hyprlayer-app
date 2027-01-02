use std::time::Duration;

use crate::agent::{Harness, OneShot};
use crate::antigravity;
use crate::claude;
use crate::codex;
use crate::error::{CoreError, Result};
use crate::opencode;
use crate::process::binaries::BinaryKind;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::providers::claude_auth_env;

pub(crate) async fn one_shot(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    if runtime.coordinator.is_stopped() {
        return Err(CoreError::RuntimeStopped);
    }
    match harness {
        Harness::Claude => claude_one_shot(runtime, model, system, prompt, timeout).await,
        Harness::Codex => codex_one_shot(runtime, model, system, prompt, timeout).await,
        Harness::Opencode => opencode_one_shot(runtime, model, system, prompt, timeout).await,
        Harness::Antigravity => antigravity_one_shot(runtime, model, system, prompt, timeout).await,
    }
}

pub(crate) async fn generate_title(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    model: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<String> {
    match harness {
        Harness::Claude => one_shot(
            runtime,
            Harness::Claude,
            model,
            claude::one_shot::TITLE_SYSTEM,
            prompt,
            timeout,
        )
        .await
        .map(|reply| reply.text),
        Harness::Codex | Harness::Opencode | Harness::Antigravity => {
            let reply = one_shot(runtime, harness, model, "", prompt, timeout).await?;
            if reply.text.is_empty() {
                return Err(CoreError::TitleGenerationEmpty {
                    provider: harness.display_name().into(),
                });
            }
            Ok(reply.text)
        }
    }
}

async fn claude_one_shot(
    runtime: &HyprlayerRuntime,
    flag: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let bin = runtime.binaries.require(BinaryKind::Claude).await?;
    let path = runtime.binaries.augmented_path().await;
    let claude_cfg = runtime.settings.get().await.providers.claude;
    let auth_env = claude_auth_env(&claude_cfg);
    claude::one_shot::run(&bin, &path, &auth_env, flag, system, prompt, timeout).await
}

async fn codex_one_shot(
    runtime: &HyprlayerRuntime,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let bin = runtime.binaries.require(BinaryKind::Codex).await?;
    let path = runtime.binaries.augmented_path().await;
    codex::one_shot::run(bin, &path, model, system, prompt, timeout).await
}

async fn opencode_one_shot(
    runtime: &HyprlayerRuntime,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let server = runtime.providers().opencode_server().await?;
    opencode::one_shot::run(
        server,
        model,
        system,
        prompt,
        timeout,
        crate::skills::local_skill_names,
    )
    .await
}

async fn antigravity_one_shot(
    runtime: &HyprlayerRuntime,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let bin = runtime.binaries.require(BinaryKind::Antigravity).await?;
    let path = runtime.binaries.augmented_path().await;
    let guard = runtime
        .agent_control_endpoint
        .as_ref()
        .map(|endpoint| (runtime.pty_agents.chat_launch_dir(), endpoint.ctl.clone()));
    antigravity::one_shot::run(bin, &path, guard, model, system, prompt, timeout).await
}
