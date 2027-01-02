//! `commitWorkstream` and the launch it shares with `shipWorkstream`.

use std::sync::Arc;

use hyprlayer_client::client::RpcClient;
use hyprlayer_core::pipeline::{COMMIT_PROMPT_DEFAULT, PromptVars, substitute_vars};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_proto::{Features, WireError};
use hyprlayer_server::streams::StreamStartOpts;
use tokio::sync::oneshot;

use crate::navigation::Navigation;

/// The workstream's live commit-stage session.
pub fn live_session(nav: &Navigation, workstream: &str, cx: &gpui::App) -> Option<String> {
    nav.sessions
        .read(cx)
        .current(cx)?
        .iter()
        .find(|a| a.workstream.id == workstream && a.session.stage == Stage::Commit)
        .map(|a| a.session.id.clone())
}

/// `actionAgentDefaults`, without the model catalog's availability checks.
pub(super) fn launch_opts(settings: &AppSettings, features: &Features) -> StreamStartOpts {
    let p = &settings.providers;
    let raw = p.default_harness.as_deref();
    let (harness, model, effort) = if raw == Some("ollama") {
        (
            Harness::from_default_setting(raw),
            p.ollama
                .commit_model
                .clone()
                .or_else(|| p.ollama.default_model.clone())
                .or_else(|| {
                    p.ollama
                        .selected_models
                        .first()
                        .map(|m| format!("ollama/{m}"))
                }),
            None,
        )
    } else {
        let chosen = Harness::from_default_setting(raw);
        let harness = Harness::parse(features.or_claude(chosen.as_str()));
        let pick = p.saved(harness, hyprlayer_core::settings::OpencodeDefault::OwnOnly);
        (
            harness,
            pick.effective_commit_model(),
            pick.effective_commit_effort(),
        )
    };
    StreamStartOpts {
        harness: Some(harness),
        model,
        effort,
        ..Default::default()
    }
}

/// `effectiveCommitText`: the built-in body if it was edited, else the default.
async fn commit_text(
    client: &RpcClient,
    workstream: &str,
    settings: &AppSettings,
) -> Result<String, WireError> {
    let body = settings
        .prompts
        .builtin_bodies
        .get("commit")
        .filter(|b| !b.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| COMMIT_PROMPT_DEFAULT.into());
    if !body.contains("{{") {
        return Ok(body);
    }
    let ctx = client.workstream_prompt_context(workstream.into()).await?;
    let vars = PromptVars {
        branch: ctx.branch,
        base_branch: ctx.base_branch,
        changed_files: ctx.changed_files,
        diff: ctx.diff,
        last_commit: ctx.last_commit,
    };
    Ok(substitute_vars(&body, &vars))
}

/// A commit's session, and its launch's outcome once the harness call returns.
pub struct Started {
    pub session: String,
    pub launched: oneshot::Receiver<Result<(), WireError>>,
}

/// The session the commit runs in: `reuse` gets the commit prompt again, else one launches.
pub async fn start(
    client: Arc<RpcClient>,
    workstream: String,
    reuse: Option<String>,
) -> Result<Started, WireError> {
    let Some(session) = reuse else {
        return launch(client, workstream, Stage::Commit).await;
    };
    let settings = client.get_bootstrap().await?.settings;
    let text = commit_text(&client, &workstream, &settings).await?;
    client
        .send_user_message(session.clone(), text, vec![], None, None, None)
        .await?;
    let (tx, launched) = oneshot::channel();
    let _ = tx.send(Ok(()));
    Ok(Started { session, launched })
}

/// A Commit or Ship session on the io thread, with no input: the server composes its first turn
/// from the stage.
pub async fn launch(
    client: Arc<RpcClient>,
    workstream: String,
    stage: Stage,
) -> Result<Started, WireError> {
    let settings = client.get_bootstrap().await?.settings;
    let (session, _prompt, _stream, events) = client
        .start_stage_session_stream(
            workstream,
            stage,
            String::new(),
            vec![],
            launch_opts(&settings, &client.server_features()),
        )
        .await?;
    let (tx, launched) = oneshot::channel();
    let id = session.id.clone();
    // The server fails a start whose connection closes before its launch call, not its stream.
    tokio::spawn(async move {
        let _ = tx.send(client.launch_and_converse(id).await);
        drop(events);
    });
    Ok(Started {
        session: session.id,
        launched,
    })
}
