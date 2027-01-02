//! The codex driver against the real, logged-in `codex app-server`: one no-tool turn to completion, then a kill.
use std::time::Duration;

use hyprlayer_core::codex::{CodexDriver, CodexPosture, SpawnConfig};
use hyprlayer_core::models::{ExitOutcome, PermissionMode, SessionEvent};

/// `HYPRLAYER_CODEX_MODEL`, else the account's first listed model, else `gpt-5.4`.
async fn smoke_model(bin: &std::path::Path) -> String {
    static MODEL: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    MODEL
        .get_or_init(|| async {
            if let Ok(model) = std::env::var("HYPRLAYER_CODEX_MODEL") {
                return model;
            }
            let path = std::env::var_os("PATH").unwrap_or_default();
            hyprlayer_core::codex::probe::probe(bin, &path)
                .await
                .ok()
                .and_then(|p| p.models.into_iter().next())
                .map_or_else(|| "gpt-5.4".into(), |m| m.id)
        })
        .await
        .clone()
}

async fn spawn_config(bin: std::path::PathBuf, permission_mode: PermissionMode) -> SpawnConfig {
    SpawnConfig {
        model: Some(smoke_model(&bin).await),
        codex_bin: bin,
        cwd: std::env::temp_dir(),
        posture: CodexPosture::from_permission_mode(permission_mode),
        prior_turns: Default::default(),
        owed_cut: None,
        add_dirs: vec![],
        skill_roots: vec![],
        resume: None,
        effort: None,
        ephemeral: true,
        env: std::env::vars().collect(),
        developer_instructions: None,
        lead: None,
        agent_sandbox: None,
        mcp_servers: None,
        disabled_mcp_servers: Vec::new(),
        extra_args: Vec::new(),
    }
}

#[tokio::test]
#[ignore = "requires a logged-in codex; makes a real API call; HYPRLAYER_CODEX_MODEL overrides the model"]
async fn drives_a_real_no_tool_turn_to_completion() {
    let codex = which::which("codex").expect("codex on PATH");
    let expected_model = smoke_model(&codex).await;
    let (driver, mut events) = CodexDriver::spawn(SpawnConfig {
        effort: Some("low".into()),
        ..spawn_config(codex, PermissionMode::Plan).await
    })
    .await
    .expect("spawn codex app-server");

    let thread_id = match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
        Ok(Ok(SessionEvent::Init {
            provider_session_id,
            model,
            ..
        })) => {
            println!("init: thread={provider_session_id} model={model:?}");
            assert!(
                !provider_session_id.is_empty(),
                "codex should mint a thread id"
            );
            assert_eq!(model.as_deref(), Some(expected_model.as_str()));
            provider_session_id
        }
        other => panic!("expected Init first, got {other:?}"),
    };
    assert_eq!(driver.thread_id(), thread_id);

    driver
        .send_user_turn(
            "Reply with exactly the word: pong. Nothing else.",
            None,
            None,
            None,
        )
        .expect("send turn");

    let mut text = String::new();
    let mut streamed = false;
    let mut turn_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);

    while !turn_done {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(SessionEvent::AssistantText { text: t, .. })) => text.push_str(&t),
            Ok(Ok(SessionEvent::PartialText { text: t, .. })) => {
                streamed = true;
                print!("{t}");
            }
            Ok(Ok(SessionEvent::TurnDone { .. })) => {
                println!("\nturn done");
                turn_done = true;
            }
            Ok(Ok(SessionEvent::Exited { outcome, code, .. })) => {
                panic!("session exited before completing the turn: {outcome:?} code={code:?}");
            }
            Ok(Ok(other)) => println!("event: {other:?}"),
            Ok(Err(_)) => break,
            Err(_) => panic!("turn did not finish within 120s"),
        }
    }

    assert!(turn_done, "the turn should have completed");
    assert!(
        streamed,
        "agentMessage deltas should have streamed. If this fails the \
         `item/agentMessage/delta` notification was renamed"
    );
    assert!(
        text.to_lowercase().contains("pong"),
        "assistant should have said pong, got: {text:?}"
    );

    driver.kill();
    let exited = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(SessionEvent::Exited { outcome, .. }) = events.recv().await {
                return outcome;
            }
        }
    })
    .await
    .expect("session should exit after kill");
    println!("exited after kill: {exited:?}");
    assert_eq!(
        exited,
        ExitOutcome::Killed,
        "an app-initiated kill is Killed"
    );
}
