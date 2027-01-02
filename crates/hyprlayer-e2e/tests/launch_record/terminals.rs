use std::path::{Path, PathBuf};

use hyprlayer_core::Stage;
use hyprlayer_core::models::{AgentControlLevel, PtyFirstPrompt, PtyLaunchSession};
use hyprlayer_core::settings::Engine;
use hyprlayer_e2e::agent_stub::{set_level, update_settings};
use hyprlayer_e2e::{Journey, Value, eventually, json, launch_capture};

use super::support::{IO, RecordEnv, compact_launches_in};

const GOLDEN: &str = match cfg!(windows) {
    true => "launch_record_terminals_windows",
    false => "launch_record_terminals_unix",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminals() {
    let (env, mut j) = RecordEnv::start(GOLDEN).await;

    let claude_bin = staged(&env, "claude");
    let codex_bin = staged(&env, "codex");
    let opencode_bin = staged(&env, "opencode");
    let agy_bin = staged(&env, "antigravity");
    let gemini_bin = stage_helper(&env, "gemini", Path::new(env!("CARGO_BIN_EXE_goal_claude")));
    let custom_bin = stage_helper(
        &env,
        "my-custom-agent",
        Path::new(env!("CARGO_BIN_EXE_goal_claude")),
    );

    configure_engines(
        &env,
        &mut j,
        &[
            ("claude-code", &claude_bin, &[]),
            ("codex", &codex_bin, &[]),
            ("opencode", &opencode_bin, &[]),
            ("antigravity", &agy_bin, &[]),
            ("gemini", &gemini_bin, &[]),
            ("my-custom-agent", &custom_bin, &["--custom-flag", "yes"]),
        ],
    )
    .await;

    record_claude_terminals(&env, &mut j).await;
    record_codex_terminals(&env, &mut j).await;
    record_opencode_terminals(&env, &mut j).await;
    record_antigravity_terminals(&env, &mut j).await;
    record_gemini_and_custom_terminals(&env, &mut j).await;

    j.finish();
}

fn staged(env: &RecordEnv, name: &str) -> PathBuf {
    env.sandbox
        .root
        .join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn stage_helper(env: &RecordEnv, name: &str, exe: &Path) -> PathBuf {
    let path = env
        .sandbox
        .root
        .join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::hard_link(exe, &path)
        .or_else(|_| hyprlayer_core::process::copy_executable(exe, &path))
        .expect("stage helper binary");
    path
}

async fn configure_engines(env: &RecordEnv, j: &mut Journey, specs: &[(&str, &Path, &[&str])]) {
    let owned: Vec<(String, String, Vec<String>)> = specs
        .iter()
        .map(|(id, path, args)| {
            (
                (*id).to_string(),
                path.display().to_string(),
                args.iter().map(|a| (*a).to_string()).collect(),
            )
        })
        .collect();
    update_settings(j, &env.client, move |s| {
        for (id, cmd, args) in &owned {
            if let Some(existing) = s.multiplexer.engines.iter_mut().find(|e| e.id == *id) {
                existing.command = cmd.clone();
                existing.args = args.clone();
            } else {
                s.multiplexer.engines.push(Engine {
                    id: id.clone(),
                    label: id.clone(),
                    command: cmd.clone(),
                    args: args.clone(),
                    ..Engine::default()
                });
            }
        }
    })
    .await;
}

async fn launch_and_capture(
    env: &RecordEnv,
    engine_id: &str,
    capture_key: &str,
    session: PtyLaunchSession,
) -> Value {
    launch_capture::clear_records(&env.sandbox, capture_key);
    let (launched, _stream_id, _events) = env
        .client
        .pty_launch_stream(env.workstream.clone(), engine_id.into(), session, 120, 40)
        .await
        .expect("pty_launch_stream");
    let got = eventually(IO, || {
        !launch_capture::read_launches(&env.sandbox, capture_key).is_empty()
    })
    .await;
    assert!(
        got,
        "{engine_id} ({capture_key}) recorded a terminal launch"
    );
    let _ = env
        .client
        .terminal_close(launched.terminal_id.clone())
        .await;
    env.scrub(json!({
        "hooked": launched.hooked,
        "hasProviderSessionId": launched.provider_session_id.is_some(),
        "launches": launch_capture::read_launches(&env.sandbox, capture_key),
    }))
}

fn plain_session() -> PtyLaunchSession {
    PtyLaunchSession {
        session_id: None,
        resume: false,
        bypass: false,
        model: None,
        permission_mode: None,
        effort: None,
        stage: None,
        first_prompt: None,
    }
}

async fn record_claude_terminals(env: &RecordEnv, j: &mut Journey) {
    j.step("terminal launches: claude-code");
    let fresh = launch_and_capture(env, "claude-code", "claude-terminal", plain_session()).await;
    let resume_id = launch_and_capture(
        env,
        "claude-code",
        "claude-terminal",
        PtyLaunchSession {
            session_id: Some("00000000-0000-4000-8000-000000000111".into()),
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let resume_latest = launch_and_capture(
        env,
        "claude-code",
        "claude-terminal",
        PtyLaunchSession {
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let bypass_and_flags = launch_and_capture(
        env,
        "claude-code",
        "claude-terminal",
        PtyLaunchSession {
            bypass: true,
            model: Some("sonnet".into()),
            permission_mode: Some("plan".into()),
            effort: Some("high".into()),
            ..plain_session()
        },
    )
    .await;
    let stage_implement = launch_and_capture(
        env,
        "claude-code",
        "claude-terminal",
        PtyLaunchSession {
            first_prompt: Some(PtyFirstPrompt {
                stage: Stage::Implement,
                input: "implement it".into(),
                attached_docs: vec![],
            }),
            ..plain_session()
        },
    )
    .await;
    set_level(j, &env.client, AgentControlLevel::Off).await;
    let unhooked = launch_and_capture(env, "claude-code", "claude-terminal", plain_session()).await;
    set_level(j, &env.client, AgentControlLevel::Full).await;

    let base = fresh["launches"][0].clone();
    j.guard(
        "recorded claude-code terminal launches",
        true,
        json!({
            "fresh": fresh,
            "resumeById": compact_launches_in(&base, resume_id),
            "resumeLatest": compact_launches_in(&base, resume_latest),
            "bypassAndFlags": compact_launches_in(&base, bypass_and_flags),
            "stageImplement": compact_launches_in(&base, stage_implement),
            "unhooked": compact_launches_in(&base, unhooked),
        }),
    );
}

async fn record_codex_terminals(env: &RecordEnv, j: &mut Journey) {
    j.step("terminal launches: codex");
    let fresh = launch_and_capture(env, "codex", "codex-terminal", plain_session()).await;
    let resume_id = launch_and_capture(
        env,
        "codex",
        "codex-terminal",
        PtyLaunchSession {
            session_id: Some("00000000-0000-4000-8000-000000000222".into()),
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let resume_latest = launch_and_capture(
        env,
        "codex",
        "codex-terminal",
        PtyLaunchSession {
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let bypass_model = launch_and_capture(
        env,
        "codex",
        "codex-terminal",
        PtyLaunchSession {
            bypass: true,
            model: Some("gpt-5.4".into()),
            ..plain_session()
        },
    )
    .await;

    set_level(j, &env.client, AgentControlLevel::Off).await;
    launch_capture::clear_records(&env.sandbox, "codex-exec");
    let unhooked = launch_and_capture(env, "codex", "codex-terminal", plain_session()).await;
    let exec_mint = env.scrub(json!(launch_capture::read_launches(
        &env.sandbox,
        "codex-exec"
    )));
    set_level(j, &env.client, AgentControlLevel::Full).await;

    let base = fresh["launches"][0].clone();
    j.guard(
        "recorded codex terminal launches including unhooked exec mint",
        true,
        json!({
            "fresh": fresh,
            "resumeById": compact_launches_in(&base, resume_id),
            "resumeLatest": compact_launches_in(&base, resume_latest),
            "bypassModel": compact_launches_in(&base, bypass_model),
            "unhooked": compact_launches_in(&base, unhooked),
            "unhookedExecMint": exec_mint,
        }),
    );
}

async fn record_opencode_terminals(env: &RecordEnv, j: &mut Journey) {
    j.step("terminal launches: opencode");
    let fresh = launch_and_capture(env, "opencode", "opencode-terminal", plain_session()).await;
    let resume_id = launch_and_capture(
        env,
        "opencode",
        "opencode-terminal",
        PtyLaunchSession {
            session_id: Some("ses_stub99".into()),
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let resume_latest = launch_and_capture(
        env,
        "opencode",
        "opencode-terminal",
        PtyLaunchSession {
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let bypass = launch_and_capture(
        env,
        "opencode",
        "opencode-terminal",
        PtyLaunchSession {
            bypass: true,
            ..plain_session()
        },
    )
    .await;
    set_level(j, &env.client, AgentControlLevel::Off).await;
    let unhooked = launch_and_capture(env, "opencode", "opencode-terminal", plain_session()).await;
    set_level(j, &env.client, AgentControlLevel::Full).await;

    let base = fresh["launches"][0].clone();
    j.guard(
        "recorded opencode terminal launches",
        true,
        json!({
            "fresh": fresh,
            "resumeById": compact_launches_in(&base, resume_id),
            "resumeLatest": compact_launches_in(&base, resume_latest),
            "bypass": compact_launches_in(&base, bypass),
            "unhooked": compact_launches_in(&base, unhooked),
        }),
    );
}

async fn record_antigravity_terminals(env: &RecordEnv, j: &mut Journey) {
    j.step("terminal launches: antigravity");
    let fresh =
        launch_and_capture(env, "antigravity", "antigravity-terminal", plain_session()).await;
    let resume_id = launch_and_capture(
        env,
        "antigravity",
        "antigravity-terminal",
        PtyLaunchSession {
            session_id: Some("00000000-0000-4000-8000-000000000333".into()),
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let resume_latest = launch_and_capture(
        env,
        "antigravity",
        "antigravity-terminal",
        PtyLaunchSession {
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let mode_and_flags = launch_and_capture(
        env,
        "antigravity",
        "antigravity-terminal",
        PtyLaunchSession {
            model: Some("gemini-4-neon".into()),
            permission_mode: Some("acceptEdits".into()),
            effort: Some("high".into()),
            ..plain_session()
        },
    )
    .await;
    let bypass = launch_and_capture(
        env,
        "antigravity",
        "antigravity-terminal",
        PtyLaunchSession {
            bypass: true,
            ..plain_session()
        },
    )
    .await;
    set_level(j, &env.client, AgentControlLevel::Off).await;
    let unhooked =
        launch_and_capture(env, "antigravity", "antigravity-terminal", plain_session()).await;
    set_level(j, &env.client, AgentControlLevel::Full).await;

    let base = fresh["launches"][0].clone();
    j.guard(
        "recorded antigravity terminal launches",
        true,
        json!({
            "fresh": fresh,
            "resumeById": compact_launches_in(&base, resume_id),
            "resumeLatest": compact_launches_in(&base, resume_latest),
            "modeAndFlags": compact_launches_in(&base, mode_and_flags),
            "bypass": compact_launches_in(&base, bypass),
            "unhooked": compact_launches_in(&base, unhooked),
        }),
    );
}

async fn record_gemini_and_custom_terminals(env: &RecordEnv, j: &mut Journey) {
    j.step("terminal launches: gemini and custom program");
    let gemini_fresh = launch_and_capture(env, "gemini", "gemini", plain_session()).await;
    let gemini_resume_id = launch_and_capture(
        env,
        "gemini",
        "gemini",
        PtyLaunchSession {
            session_id: Some("00000000-0000-4000-8000-000000000444".into()),
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let gemini_resume_latest = launch_and_capture(
        env,
        "gemini",
        "gemini",
        PtyLaunchSession {
            resume: true,
            ..plain_session()
        },
    )
    .await;
    let gemini_bypass = launch_and_capture(
        env,
        "gemini",
        "gemini",
        PtyLaunchSession {
            bypass: true,
            ..plain_session()
        },
    )
    .await;

    let custom_fresh =
        launch_and_capture(env, "my-custom-agent", "my-custom-agent", plain_session()).await;
    let custom_resume = launch_and_capture(
        env,
        "my-custom-agent",
        "my-custom-agent",
        PtyLaunchSession {
            resume: true,
            bypass: true,
            ..plain_session()
        },
    )
    .await;

    let gemini_base = gemini_fresh["launches"][0].clone();
    let custom_base = custom_fresh["launches"][0].clone();
    j.guard(
        "recorded gemini and custom program terminal launches",
        true,
        json!({
            "gemini": {
                "fresh": gemini_fresh,
                "resumeById": compact_launches_in(&gemini_base, gemini_resume_id),
                "resumeLatest": compact_launches_in(&gemini_base, gemini_resume_latest),
                "bypass": compact_launches_in(&gemini_base, gemini_bypass),
            },
            "custom": {
                "fresh": custom_fresh,
                "resumeBypass": compact_launches_in(&custom_base, custom_resume),
            },
        }),
    );
}
