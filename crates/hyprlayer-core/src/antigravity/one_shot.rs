use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use hyprlayer_models::{PermissionMode, SessionEvent, Stage};
use tokio::sync::broadcast;

use super::{AgyDriver, AgyGuardPolicy, AgyPosture, Debt, SpawnConfig, guard as agy_guard};
use crate::contract::launch::{OneShot, drain_title};
use crate::error::Result;
use crate::process::Exec;

pub async fn run(
    bin: PathBuf,
    path: &OsStr,
    guard: Option<(PathBuf, PathBuf)>,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let posture = AgyPosture::for_stage(Stage::General, PermissionMode::DontAsk);
    let mut policy = AgyGuardPolicy {
        stage_guard: posture.stage_guard(),
        dont_ask: posture.dont_ask,
        report_only: false,
        thoughts_roots: Vec::new(),
        protected_roots: Vec::new(),
        allowed_tools: None,
        disallowed_tools: Vec::new(),
        rules: Vec::new(),
        allowed_delegates: None,
        denied_delegates: Vec::new(),
    };
    let mut add_dirs = Vec::new();
    let launch_dir = guard.and_then(|(dir, ctl)| {
        policy.protected_roots.push(dir.clone());
        match agy_guard::write_stage_guard_dir(&dir, &ctl, &policy, None) {
            Ok(agy_dir) => {
                add_dirs.push(agy_dir);
                Some(dir)
            }
            Err(_) => {
                policy.protected_roots.pop();
                let _ = std::fs::remove_dir_all(&dir);
                None
            }
        }
    });

    let created_session_id = Arc::new(StdMutex::new(None));
    let (driver, mut rx) = match AgyDriver::spawn(SpawnConfig {
        agy_bin: bin.clone(),
        cwd: std::env::temp_dir(),
        stage: Stage::General,
        permission_mode: PermissionMode::DontAsk,
        posture,
        policy,
        shell_check: None,
        agy_settings_paths: Vec::new(),
        prior_thread_tokens: 0,
        owed: Debt::None,
        add_dirs,
        mcp_servers: Vec::new(),
        resume: None,
        owed_cut: None,
        model: (!model.is_empty()).then(|| model.to_string()),
        effort: None,
        append_system_prompt: (!system.is_empty()).then(|| system.to_string()),
        lead_system_prompt: None,
        lead_ask: None,
        env: vec![("PATH".to_string(), path.to_string_lossy().into_owned())],
        launch_dir,
        on_title: None,
        created_session_id: Some(created_session_id.clone()),
    })
    .await
    {
        Ok(started) => started,
        Err(e) => {
            if let Some(sid) = created_session_id.lock().ok().and_then(|mut g| g.take()) {
                cleanup_conversation(&bin, path, &sid).await;
            }
            return Err(e);
        }
    };

    let provider_sid = driver.provider_session_id().to_string();
    let collected = match driver.send_user_turn(prompt, None, None, None, false) {
        Ok(()) => Ok(drain_title(&mut rx, timeout).await),
        Err(e) => Err(e),
    };
    driver.kill();
    drop(driver);
    wait_driver_exit(&mut rx, Duration::from_secs(3)).await;
    cleanup_conversation(&bin, path, &provider_sid).await;
    Ok(OneShot {
        text: collected?.unwrap_or_default(),
        cost_usd: None,
    })
}

async fn wait_driver_exit(rx: &mut broadcast::Receiver<SessionEvent>, timeout: Duration) {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            ev = rx.recv() => match ev {
                Ok(SessionEvent::Exited { .. })
                | Err(broadcast::error::RecvError::Closed) => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
            }
        }
    }
}

fn is_canonical_uuid(id: &str) -> bool {
    id.len() == 36
        && uuid::Uuid::try_parse(id)
            .is_ok_and(|parsed| parsed.hyphenated().to_string().eq_ignore_ascii_case(id))
}

async fn cleanup_conversation(bin: &Path, path: &OsStr, sid: &str) {
    // WHY: `agy conversations clean` prefix-matches short ids, so only a full canonical UUID
    // returned by this one-shot's own `session/new` may be passed after `--`.
    if !is_canonical_uuid(sid) {
        tracing::debug!("skipping antigravity cleanup for non-UUID session id {sid:?}");
        return;
    }
    match Exec::new(bin)
        .args(["conversations", "clean", "--yes", "--", sid])
        .env("PATH", path)
        .timeout(Duration::from_secs(10))
        .run_unchecked()
        .await
    {
        Ok(out) if out.exit_code == Some(0) => {}
        Ok(out) => tracing::debug!(
            "antigravity conversations clean {sid} exited {:?}: {}",
            out.exit_code,
            out.stderr.trim()
        ),
        Err(e) => tracing::debug!("antigravity conversations clean {sid} failed: {e}"),
    }
}
