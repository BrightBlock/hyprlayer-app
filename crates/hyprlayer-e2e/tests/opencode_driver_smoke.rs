//! The OpenCode driver against a real `opencode serve`, reached through a runtime on a
//! throwaway profile and run on an OpenCode Zen free model, so a run spends nothing.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::agent::AgentDriver;
use hyprlayer_core::models::SessionEvent;
use hyprlayer_core::opencode::runtime::{OpenCodeDriver, OpenCodeServer};
use hyprlayer_core::{HyprlayerRuntime, RuntimeEnvironment, RuntimeOptions, RuntimePaths};
use tokio::sync::broadcast;

/// A throwaway profile's environment, with no login shell and the real `PATH`, so the resolver finds opencode.
fn environment(home: &Path) -> RuntimeEnvironment {
    let mut process_env = BTreeMap::new();
    process_env.insert(
        OsString::from("SHELL"),
        OsString::from(home.join("no-such-shell")),
    );
    if let Some(path) = std::env::var_os("PATH") {
        process_env.insert(OsString::from("PATH"), path);
    }
    RuntimeEnvironment {
        home_dir: home.to_path_buf(),
        process_cwd: home.to_path_buf(),
        process_env,
        env_overlay: Default::default(),
    }
}

fn paths(root: &Path) -> RuntimePaths {
    RuntimePaths {
        hyprlayer_config_file: root.join("config/hyprlayer.json"),
        app_config_dir: root.join("app-config"),
        app_data_dir: root.join("app-data"),
        default_worktree_root: root.join("worktrees"),
        default_repos_root: root.join("repos"),
        opencode_config_file: root.join("opencode/opencode.json"),
        opencode_auth_file: root.join("opencode/auth.json"),
        opencode_data_dir: root.join("opencode/data"),
        claude_config_dir: root.join("claude"),
        claude_managed_settings_files: Vec::new(),
        codex_home: root.join("codex"),
        agent_roots: Vec::new(),
        download_dir: root.join("downloads"),
    }
}

/// A schema-current config, so `start()` never shells the hyprlayer CLI.
fn write_inputs(paths: &RuntimePaths) {
    for dir in [
        paths.hyprlayer_config_file.parent().unwrap(),
        &paths.app_config_dir,
        &paths.app_data_dir,
        paths.opencode_config_file.parent().unwrap(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&paths.hyprlayer_config_file, r#"{"version": 4}"#).unwrap();
    std::fs::write(paths.app_config_dir.join("settings.json"), "{}").unwrap();
    std::fs::write(&paths.opencode_config_file, "{}").unwrap();
    std::fs::write(&paths.opencode_auth_file, "{}").unwrap();
}

/// `HYPRLAYER_OPENCODE_FREE_MODEL`, else the first `opencode/*-free` model the server offers.
async fn free_model(server: &OpenCodeServer) -> String {
    if let Ok(model) = std::env::var("HYPRLAYER_OPENCODE_FREE_MODEL") {
        return model;
    }
    let registry = server
        .provider_models()
        .await
        .expect("opencode lists its models");
    let mut free: Vec<&str> = registry
        .get("opencode")
        .into_iter()
        .flatten()
        .map(|(id, _)| id.as_str())
        .filter(|id| id.ends_with("-free"))
        .collect();
    free.sort_unstable();
    let model = free.first().expect("opencode offers a free model");
    format!("opencode/{model}")
}

/// One OpenCode session on the profile's shared server.
struct Live {
    runtime: Arc<HyprlayerRuntime>,
    driver: Arc<OpenCodeDriver>,
    events: broadcast::Receiver<SessionEvent>,
    _root: tempfile::TempDir,
}

impl Live {
    async fn open() -> Self {
        let root = tempfile::tempdir().expect("temp profile");
        let paths = paths(root.path());
        write_inputs(&paths);
        let home = root.path().join("home");
        let cwd = root.path().join("work");
        for dir in [&home, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let runtime = HyprlayerRuntime::open(RuntimeOptions::new(environment(&home), paths))
            .await
            .expect("open the runtime");
        runtime.start().await.expect("start the runtime");
        let server = runtime
            .providers()
            .opencode_server()
            .await
            .expect("start opencode serve");
        let model = free_model(&server).await;
        println!("model: {model}");
        let cwd = cwd.to_string_lossy().into_owned();
        let (driver, events) = OpenCodeDriver::spawn(
            server,
            &cwd,
            Some(model),
            None,
            None,
            Default::default(),
            hyprlayer_core::skills::local_skill_names,
        )
        .await
        .expect("open an opencode session");
        Self {
            runtime,
            driver,
            events,
            _root: root,
        }
    }

    async fn close(self) {
        self.driver.kill();
        self.driver.delete_session().await;
        self.runtime.shutdown().await;
    }

    async fn turn(&mut self, text: &str) -> Turn {
        self.driver
            .send_user_turn(text, None, None, None)
            .expect("send turn");
        next_turn(&mut self.events).await
    }
}

#[derive(Debug)]
struct Turn {
    status: Option<String>,
    cost_usd: Option<f64>,
}

async fn next_turn(events: &mut broadcast::Receiver<SessionEvent>) -> Turn {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(SessionEvent::AssistantText { text, .. })) => print!("{text}"),
            Ok(Ok(SessionEvent::TurnDone {
                turn_status,
                cost_usd,
                ..
            })) => {
                return Turn {
                    status: turn_status,
                    cost_usd,
                };
            }
            Ok(Ok(SessionEvent::Exited { outcome, .. })) => {
                panic!("session exited mid-turn: {outcome:?}")
            }
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(_)) => panic!("event channel closed mid-turn"),
            Err(_) => panic!("the turn did not end within 120s"),
        }
    }
}

#[tokio::test]
#[ignore = "requires opencode; runs an opencode/*-free model (or HYPRLAYER_OPENCODE_FREE_MODEL)"]
async fn a_completed_turn_reports_completed_with_cumulative_cost() {
    let mut live = Live::open().await;
    let first = live.turn("Reply with exactly the word: one.").await;
    let second = live.turn("Reply with exactly the word: two.").await;
    let so_far = live.driver.usage_so_far().cost_usd;
    println!("{first:?}\n{second:?}\nusage so far: {so_far:?}");
    live.close().await;
    assert_eq!(first.status.as_deref(), Some("completed"));
    assert_eq!(second.status.as_deref(), Some("completed"));
    let (Some(before), Some(after)) = (first.cost_usd, second.cost_usd) else {
        panic!("a turn reported no cost: {first:?}, {second:?}");
    };
    assert!(
        after >= before,
        "the cost is the session's running total: {before}, then {after}"
    );
    assert_eq!(so_far, Some(after), "usage_so_far reads the same total");
    assert_eq!(after, 0.0, "a free model spends nothing");
}
