//! Setup that scenarios share once another scenario has already put it under
//! guard; calls are still recorded in the transcript.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use hyprlayer_core::WorktreeMode;
use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::rpc::Request;
use serde_json::{Value, json};

use crate::{Journey, Sandbox, server_binary, text};

/// Onboards a fresh profile the way the desktop's onboarding screen does, then
/// imports `repo`. Returns the registered project path.
pub async fn onboard_and_import(
    j: &mut Journey,
    client: &RpcClient,
    sandbox: &Sandbox,
    repo: &Path,
) -> String {
    onboard(j, client).await;
    let project = j
        .call(
            client,
            Request::ImportProject {
                path: sandbox.as_given(repo).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import_project");
    text(&project, "/path")
}

/// The onboarding screen's thoughts setup, at the default location.
pub async fn onboard(j: &mut Journey, client: &RpcClient) {
    let probe = j
        .call(client, Request::ProbeDefaultThoughts {})
        .await
        .expect("probe_default_thoughts");
    j.call(
        client,
        Request::InitThoughtsRepo {
            user: "e2e".into(),
            source: ThoughtsSource::Create {
                path: text(&probe, "/default_path"),
            },
        },
    )
    .await
    .expect("init_thoughts_repo");
}

/// An isolated workstream off `main`; its id and slug are aliased in the artifact.
pub async fn create_workstream(
    j: &mut Journey,
    client: &RpcClient,
    project: &str,
    title: &str,
) -> Value {
    let view = j
        .call(
            client,
            Request::CreateWorkstream {
                project_path: project.to_string(),
                title: title.to_string(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: None,
                branch_prefix: None,
            },
        )
        .await
        .expect("create_workstream");
    let slug = text(&view, "/item/slug");
    j.alias(text(&view, "/item/id"), "$WS");
    if let Some((stem, _)) = slug.rsplit_once('-') {
        j.alias(&slug, format!("{stem}-$SUFFIX"));
    }
    view
}

pub fn claude_removes(sandbox: &Sandbox, worktree: &Path) {
    let mut hook = std::process::Command::new(server_binary())
        .args(["hook", "claude", "WorktreeRemove"])
        .env_clear()
        .envs(sandbox.server_env())
        .current_dir(&sandbox.home)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run the hook");
    let payload = json!({ "worktree_path": worktree }).to_string();
    hook.stdin
        .take()
        .expect("the hook's stdin")
        .write_all(payload.as_bytes())
        .expect("send the payload");
    assert!(hook.wait().expect("wait for the hook").success());
}
