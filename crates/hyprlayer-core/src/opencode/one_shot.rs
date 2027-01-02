use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::runtime::{OpenCodeDriver, OpenCodeServer};
use crate::contract::driver::AgentDriver;
use crate::contract::launch::{OneShot, drain_title};
use crate::error::{CoreError, Result};

// WHY: OpenCode sessions take no system prompt of their own, so it leads the turn.
pub async fn run(
    server: Arc<OpenCodeServer>,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
    local_skills: fn(&str, &Path) -> HashSet<String>,
) -> Result<OneShot> {
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let (driver, mut rx) = OpenCodeDriver::spawn(
        server,
        &cwd,
        Some(model.to_string()),
        None,
        None,
        Default::default(),
        local_skills,
    )
    .await
    .map_err(|detail| CoreError::Opencode { detail })?;

    let turn = if system.is_empty() {
        prompt.to_string()
    } else {
        format!("{system}\n\n{prompt}")
    };
    driver.send_user_turn(&turn, None, None, None)?;
    let collected = drain_title(&mut rx, timeout).await;
    driver.kill();
    driver.delete_session().await;
    Ok(OneShot {
        text: collected.unwrap_or_default(),
        cost_usd: None,
    })
}
