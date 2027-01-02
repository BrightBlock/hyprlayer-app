//! The claude driver against the real, logged-in `claude`: one no-tool turn to completion, then a kill.
use std::time::Duration;

use hyprlayer_core::claude::{ClaudeDriver, SpawnConfig};
use hyprlayer_core::models::{ExitOutcome, PermissionMode, SessionEvent};

#[tokio::test]
#[ignore = "requires a logged-in claude; makes a real API call"]
async fn drives_a_real_no_tool_turn_to_completion() {
    let claude = which::which("claude").expect("claude on PATH");
    let cwd = std::env::temp_dir();
    let session_id = uuid::Uuid::new_v4().to_string();

    let (driver, mut events) = ClaudeDriver::spawn(SpawnConfig {
        claude_bin: claude,
        cwd,
        session_id,
        permission_mode: PermissionMode::Default,
        allowed_tools: vec![],
        disallowed_tools: vec![],
        tools: None,
        chat_hooks: None,
        chat_guard_policy: None,
        extra_settings: None,
        strict_mcp_config: false,
        add_dirs: vec![],
        resume: None,
        resume_at: None,
        rewound: true,
        fork: false,
        max_budget_usd: Some(1.0),
        model: None,
        effort: None,
        chrome: false,
        auto_compact_window: None,
        agent: None,
        helper_agents: Vec::new(),
        helper_ctl: None,
        append_system_prompt: None,
        fresh_system_prompt: false,
        env: std::env::vars().collect(),
        claude_config_dir: std::env::home_dir().map(|h| h.join(".claude")),
        claude_managed_settings_files: Vec::new(),
        home_dir: std::env::home_dir(),
        mcp_config: None,
        has_hyprlayer_mcp: false,
        plugin_dir: None,
        launch_dir: std::env::temp_dir().join(format!("hyprlayer-smoke-{}", uuid::Uuid::new_v4())),
        claude_version: None,
    })
    .expect("spawn claude");

    driver
        .send_user_turn(
            "Reply with exactly the word: pong. Nothing else.",
            None,
            None,
            None,
        )
        .expect("send turn");

    let mut text = String::new();
    let mut got_init = false;
    let mut turn_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);

    while !turn_done {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(SessionEvent::Init { model, .. })) => {
                got_init = true;
                println!("init: model={model:?}");
            }
            Ok(Ok(SessionEvent::AssistantText { text: t, .. })) => text.push_str(&t),
            Ok(Ok(SessionEvent::PartialText { text: t, .. })) => print!("{t}"),
            Ok(Ok(SessionEvent::TurnDone { cost_usd, .. })) => {
                println!("\nturn done: cost={cost_usd:?}");
                turn_done = true;
            }
            Ok(Ok(SessionEvent::Exited { outcome, code, .. })) => {
                panic!("session exited before completing the turn: {outcome:?} code={code:?}");
            }
            Ok(Ok(other)) => println!("event: {other:?}"),
            Ok(Err(_)) => break,
            Err(_) => panic!("turn did not finish within 60s"),
        }
    }

    assert!(got_init, "should have seen an init event");
    assert!(turn_done, "the turn should have completed");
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
