use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_models::PermissionMode;

use super::{CodexDriver, CodexPosture, SpawnConfig};
use crate::contract::launch::{OneShot, drain_title};
use crate::error::Result;

pub async fn run(
    bin: PathBuf,
    path: &OsStr,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let (driver, mut rx) = CodexDriver::spawn(SpawnConfig {
        codex_bin: bin,
        cwd: std::env::temp_dir(),
        prior_turns: Default::default(),
        owed_cut: None,
        posture: CodexPosture::from_permission_mode(PermissionMode::Plan),
        add_dirs: Vec::new(),
        skill_roots: Vec::new(),
        resume: None,
        model: (!model.is_empty()).then(|| model.to_string()),
        effort: None,
        ephemeral: true,
        env: vec![("PATH".to_string(), path.to_string_lossy().into_owned())],
        developer_instructions: (!system.is_empty()).then(|| system.to_string()),
        lead: None,
        agent_sandbox: None,
        mcp_servers: None,
        disabled_mcp_servers: Vec::new(),
        extra_args: Vec::new(),
    })
    .await?;

    driver.send_user_turn(prompt, None, None, None)?;
    let collected = drain_title(&mut rx, timeout).await;
    driver.kill();
    Ok(OneShot {
        text: collected.unwrap_or_default(),
        cost_usd: None,
    })
}
