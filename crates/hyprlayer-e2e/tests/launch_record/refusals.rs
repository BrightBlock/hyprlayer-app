use std::path::Path;

use hyprlayer_core::WorktreeMode;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, codex_lead_stub, eventually, goal_stub, json,
    launch_capture,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

use super::diff::diff_against;
use super::support::{
    AgentFixtures, IO, RecordEnv, db_session_state, leftover_dirs, resume_and_complete,
    rewind_session, start_and_complete,
};

const GOLDEN: &str = match cfg!(windows) {
    true => "launch_record_refusals_windows",
    false => "launch_record_refusals_unix",
};

const HARNESSES: [Harness; 4] = [
    Harness::Claude,
    Harness::Codex,
    Harness::Opencode,
    Harness::Antigravity,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusals() {
    let (env, mut j) = RecordEnv::start(GOLDEN).await;
    let agents = env.install_agents(&mut j).await;

    record_binary_missing(&mut j).await;
    record_thoughts_not_set_up(&env, &mut j).await;
    record_old_claude_before_aside(&env, &mut j, &agents).await;
    record_confined_unusable_before_aside(&env, &mut j, &agents).await;
    record_exit_before_handshake(&env, &mut j, &agents).await;
    record_claude_refuses_resume_at(&env, &mut j).await;
    record_stopped_while_starting(&env, &mut j).await;

    j.finish();
}

async fn onboard_isolated_workstream(
    client: &RpcClient,
    sandbox: &Sandbox,
    repo: &Path,
    title: &str,
) -> String {
    let probe = client
        .probe_default_thoughts()
        .await
        .expect("probe_default_thoughts");
    client
        .init_thoughts_repo(
            "e2e".into(),
            ThoughtsSource::Create {
                path: probe.default_path,
            },
        )
        .await
        .expect("init_thoughts_repo");
    let project = client
        .import_project(
            sandbox.as_given(repo).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("import_project");
    let view = client
        .create_workstream(
            project.path,
            title.into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await
        .expect("create_workstream");
    view.item.id
}

async fn record_binary_missing(j: &mut Journey) {
    j.step("refusal 1: binary missing on all four providers");
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("missing", &[("README.md", "# m\n")]);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let ws = onboard_isolated_workstream(&client, &sandbox, &repo, "Missing").await;
    let mut out = serde_json::Map::new();
    for harness in HARNESSES {
        let model = match harness {
            Harness::Opencode => Some("opencode/stub-free".to_string()),
            Harness::Claude | Harness::Codex | Harness::Antigravity => None,
        };
        let (session, _, _, _) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "hello".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(harness),
                    model,
                    ..Default::default()
                },
            )
            .await
            .expect("create session row");
        let err = client
            .call(Request::LaunchAndConverse {
                session_id: session.id.clone(),
            })
            .await
            .expect_err("launch must fail without binary");
        out.insert(
            harness.as_str().into(),
            json!({
                "error": { "code": err.code, "message": err.message },
                "db": db_session_state(&sandbox, &session.id),
                "leftover": leftover_dirs(&sandbox, &session.id),
            }),
        );
    }
    j.guard(
        "all four providers refuse missing binary with clean leftovers",
        out.len() == HARNESSES.len(),
        Value::Object(out),
    );
}

async fn record_thoughts_not_set_up(env: &RecordEnv, j: &mut Journey) {
    j.step("refusal 2: thoughts not set up refuses three providers and allows opencode");
    let cli_path = env.sandbox.cli_config();
    let saved_cli = std::fs::read_to_string(&cli_path).expect("read cli config");
    let mut stripped: Value = serde_json::from_str(&saved_cli).expect("parse cli config");
    if let Some(obj) = stripped.as_object_mut() {
        obj.remove("thoughts");
    }
    std::fs::write(
        &cli_path,
        serde_json::to_vec_pretty(&stripped).expect("encode stripped cli config"),
    )
    .expect("write stripped cli config");

    let mut out = serde_json::Map::new();
    for harness in HARNESSES {
        let model = match harness {
            Harness::Opencode => Some("opencode/stub-free".to_string()),
            Harness::Claude | Harness::Codex | Harness::Antigravity => None,
        };
        let (session, _, _, mut events) = env
            .client
            .start_stage_session_stream(
                env.workstream.clone(),
                Stage::General,
                "no thoughts".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(harness),
                    model,
                    ..Default::default()
                },
            )
            .await
            .expect("create session row");
        let res = env
            .client
            .call(Request::LaunchAndConverse {
                session_id: session.id.clone(),
            })
            .await;
        let entry = match res {
            Ok(_) => {
                super::support::wait_turn_done(&mut events).await;
                let _ = env.client.kill_session(session.id.clone()).await;
                json!({
                    "started": true,
                    "db": db_session_state(&env.sandbox, &session.id),
                })
            }
            Err(err) => json!({
                "started": false,
                "error": { "code": err.code, "message": err.message },
                "db": db_session_state(&env.sandbox, &session.id),
                "leftover": leftover_dirs(&env.sandbox, &session.id),
            }),
        };
        out.insert(harness.as_str().into(), env.scrub(entry));
    }

    std::fs::write(&cli_path, saved_cli).expect("restore cli config");
    let ok = out["opencode"]["started"] == json!(true)
        && out["claude"]["error"]["code"] == json!("config_missing")
        && out["codex"]["error"]["code"] == json!("config_missing")
        && out["antigravity"]["error"]["code"] == json!("config_missing");
    j.guard(
        "opencode starts without thoughts while claude, codex, and antigravity refuse",
        ok,
        Value::Object(out),
    );
}

async fn record_old_claude_before_aside(env: &RecordEnv, j: &mut Journey, agents: &AgentFixtures) {
    j.step(
        "refusal 3: old claude with limited agent on start-over resume leaves transcript intact",
    );
    let s = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "initial limited turn",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            agent_key: Some(agents.rules_key.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("initial limited claude session");
    let _ = env.client.kill_session(s.id.clone()).await;

    goal_stub::control(&env.sandbox, "version", "2.1.280 (Claude Code)\n");
    let claude_bin = env
        .sandbox
        .root
        .join("bin")
        .join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    let _ = env
        .client
        .call(Request::SetBinaryOverride {
            kind: BinaryKind::Claude,
            path: Some(claude_bin.display().to_string()),
        })
        .await;

    let rewound = rewind_session(&env.client, &s.id, 1).await;
    let db = db_session_state(&env.sandbox, &s.id);
    let leftover = leftover_dirs(&env.sandbox, &s.id);

    goal_stub::clear(&env.sandbox, "version");
    let _ = env
        .client
        .call(Request::SetBinaryOverride {
            kind: BinaryKind::Claude,
            path: Some(claude_bin.display().to_string()),
        })
        .await;

    let untouched = leftover["transcripts"] == json!(["active.jsonl"]);
    j.guard(
        "old claude refuses with binary_too_old and does not move the transcript aside",
        rewound["refused"] == json!("binary_too_old") && untouched,
        env.scrub(json!({
            "error": rewound,
            "db": db,
            "leftover": leftover,
        })),
    );
}

async fn record_confined_unusable_before_aside(
    env: &RecordEnv,
    j: &mut Journey,
    agents: &AgentFixtures,
) {
    j.step("refusal 4: confined agent with unusable folder leaves transcript intact");
    let started = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "initial confined turn",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            agent_key: Some(agents.confined_key.clone()),
            ..Default::default()
        },
    )
    .await;
    let evidence = match started {
        Err(err) => env.scrub(json!({
            "refusedAtStart": { "code": err.code, "message": err.message },
        })),
        Ok(s) => {
            let _ = env.client.kill_session(s.id.clone()).await;
            let dot_git = Path::new(&env.worktree).join(".git");
            let saved_git = std::fs::read_to_string(&dot_git).expect("read .git file");
            std::fs::write(&dot_git, "gitdir: /nonexistent/invalid/gitdir\n").expect("tamper .git");
            let rewound = rewind_session(&env.client, &s.id, 1).await;
            let db = db_session_state(&env.sandbox, &s.id);
            let leftover = leftover_dirs(&env.sandbox, &s.id);
            std::fs::write(&dot_git, saved_git).expect("restore .git file");
            env.scrub(json!({
                "error": rewound,
                "db": db,
                "leftover": leftover,
            }))
        }
    };
    let ok = if cfg!(windows) {
        evidence["refusedAtStart"]["code"] == json!("chat_agent_protection_unsupported")
    } else {
        evidence["error"]["refused"] == json!("chat_agent_sandbox_unavailable")
            && evidence["leftover"]["transcripts"] == json!(["active.jsonl"])
    };
    j.guard(
        "unusable confined folder refuses before moving the transcript",
        ok,
        evidence,
    );
}

async fn record_exit_before_handshake(env: &RecordEnv, j: &mut Journey, agents: &AgentFixtures) {
    j.step("refusal 5: process exits before handshake cleans up on each provider");
    let (cx_clean, cx_rec) = run_codex_exit_early(env, agents).await;
    let (agy_clean, agy_rec) = run_agy_exit_early(env).await;
    let cl_rec = run_claude_broken_spawn(env).await;
    let oc_rec = run_opencode_exit_early().await;

    j.guard(
        "early exit cleans up launch dirs, db state, and restores claude aside transcript",
        cx_clean
            && agy_clean
            && cl_rec["leftover"]["transcripts"] == json!(["active.jsonl"])
            && cl_rec["leftover"]["launchDirCount"] == json!(0),
        json!({
            "claude": cl_rec,
            "codex": cx_rec,
            "antigravity": agy_rec,
            "opencode": oc_rec,
        }),
    );
}

async fn run_codex_exit_early(env: &RecordEnv, agents: &AgentFixtures) -> (bool, Value) {
    codex_lead_stub::set_control(&env.sandbox, "exit-early");
    let (sess, _, _, _) = env
        .client
        .start_stage_session_stream(
            env.workstream.clone(),
            Stage::General,
            "codex early exit".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(agents.codex_rules_key.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("create codex session");
    let err = env
        .client
        .call(Request::LaunchAndConverse {
            session_id: sess.id.clone(),
        })
        .await
        .expect_err("codex early exit must fail");
    codex_lead_stub::clear_control(&env.sandbox, "exit-early");
    let clean = eventually(IO, || {
        leftover_dirs(&env.sandbox, &sess.id)["launchDirCount"] == json!(0)
    })
    .await;
    let rec = env.scrub(json!({
        "error": { "code": err.code },
        "db": db_session_state(&env.sandbox, &sess.id),
        "leftover": leftover_dirs(&env.sandbox, &sess.id),
    }));
    (clean, rec)
}

async fn run_agy_exit_early(env: &RecordEnv) -> (bool, Value) {
    let flag = env.sandbox.root.join("agy-control").join("exit-early");
    std::fs::create_dir_all(flag.parent().expect("agy control")).expect("create agy dir");
    std::fs::write(&flag, "1").expect("write agy exit-early");
    let (sess, _, _, _) = env
        .client
        .start_stage_session_stream(
            env.workstream.clone(),
            Stage::Validate,
            "agy early exit".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                ..Default::default()
            },
        )
        .await
        .expect("create agy session");
    let err = env
        .client
        .call(Request::LaunchAndConverse {
            session_id: sess.id.clone(),
        })
        .await
        .expect_err("agy early exit must fail");
    let _ = std::fs::remove_file(&flag);
    let clean = eventually(IO, || {
        leftover_dirs(&env.sandbox, &sess.id)["launchDirCount"] == json!(0)
    })
    .await;
    let rec = env.scrub(json!({
        "error": { "code": err.code },
        "db": db_session_state(&env.sandbox, &sess.id),
        "leftover": leftover_dirs(&env.sandbox, &sess.id),
    }));
    (clean, rec)
}

async fn run_claude_broken_spawn(env: &RecordEnv) -> Value {
    let sess = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "before spawn fail",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            ..Default::default()
        },
    )
    .await
    .expect("create claude session");
    let _ = env.client.kill_session(sess.id.clone()).await;
    let broken_path = env.sandbox.root.join("broken-claude");
    std::fs::write(&broken_path, "#!/nonexistent/hyprlayer-e2e-interp\n")
        .expect("write broken claude");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&broken_path, std::fs::Permissions::from_mode(0o755));
    }
    let _ = env
        .client
        .call(Request::SetBinaryOverride {
            kind: BinaryKind::Claude,
            path: Some(broken_path.display().to_string()),
        })
        .await;
    let rewound = rewind_session(&env.client, &sess.id, 1).await;
    let rec = env.scrub(json!({
        "error": rewound,
        "db": db_session_state(&env.sandbox, &sess.id),
        "leftover": leftover_dirs(&env.sandbox, &sess.id),
    }));
    let claude_bin = env
        .sandbox
        .root
        .join("bin")
        .join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    let _ = env
        .client
        .call(Request::SetBinaryOverride {
            kind: BinaryKind::Claude,
            path: Some(claude_bin.display().to_string()),
        })
        .await;
    rec
}

async fn run_opencode_exit_early() -> Value {
    let sandbox = Sandbox::new();
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    launch_capture::enable(&sandbox);
    launch_capture::set_flag(&sandbox, "opencode-exit-early", "1");
    let repo = sandbox.fixture_repo("oc-early", &[("README.md", "# o\n")]);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let ws = onboard_isolated_workstream(&client, &sandbox, &repo, "OcEarly").await;
    let (sess, _, _, _) = client
        .start_stage_session_stream(
            ws,
            Stage::General,
            "oc early".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("create oc session");
    let err = client
        .call(Request::LaunchAndConverse {
            session_id: sess.id.clone(),
        })
        .await
        .expect_err("opencode early exit must fail");
    json!({
        "error": { "code": err.code },
        "db": db_session_state(&sandbox, &sess.id),
        "leftover": leftover_dirs(&sandbox, &sess.id),
    })
}

async fn record_claude_refuses_resume_at(env: &RecordEnv, j: &mut Journey) {
    j.step("refusal 6: claude refuses resume-session-at and falls back to whole chat");
    let s = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "turn one",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            ..Default::default()
        },
    )
    .await
    .expect("turn 1");
    let _ = env.client.kill_session(s.id.clone()).await;
    resume_and_complete(&env.client, &s.id, "turn two")
        .await
        .expect("turn 2");
    let _ = env.client.kill_session(s.id.clone()).await;
    launch_capture::clear_records(&env.sandbox, "claude");
    launch_capture::set_flag(&env.sandbox, "claude-refuse-resume-at", "1");
    let rewound = rewind_session(&env.client, &s.id, 2).await;
    resume_and_complete(&env.client, &s.id, "after refusal")
        .await
        .expect("fallback resume");
    launch_capture::clear_flag(&env.sandbox, "claude-refuse-resume-at");
    let _ = env.client.kill_session(s.id.clone()).await;

    let launches = launch_capture::read_launches(&env.sandbox, "claude");
    let log = env
        .client
        .get_session_log(s.id.clone())
        .await
        .expect("session log");
    let errors: Vec<String> = log
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::ProtocolError { detail, .. } => Some(detail.clone()),
            _ => None,
        })
        .collect();
    let scrubbed_launches = env.scrub(json!(launches));
    let compact_launches = match scrubbed_launches.as_array().map(Vec::as_slice) {
        Some([first, rest @ ..]) => {
            let mut items = Vec::with_capacity(1 + rest.len());
            items.push(first.clone());
            for item in rest {
                items.push(diff_against(first, item));
            }
            Value::Array(items)
        }
        _ => scrubbed_launches,
    };
    j.guard(
        "claude runs twice in separate launch dirs and logs one protocol error",
        launches.len() == 2 && errors.len() == 1,
        json!({
            "rewind": env.scrub(rewound),
            "launchCount": launches.len(),
            "protocolErrors": env.scrub(json!(errors)),
            "launches": compact_launches,
        }),
    );
}

async fn record_stopped_while_starting(env: &RecordEnv, j: &mut Journey) {
    j.step(
        "refusal 7: stopped while starting on plain chat, start-over resume, and opencode rewind",
    );
    let (plain_ok, plain_rec) = run_stop_during_codex_resume(env, false).await;
    let (so_ok, so_rec) = run_stop_during_codex_resume(env, true).await;
    let (oc_ok, oc_rec) = run_stop_during_opencode_rewind(env).await;

    j.guard(
        "stop during start returns session_stopped on plain, start-over, and opencode-rewind",
        plain_ok && so_ok && oc_ok,
        json!({
            "plainCodex": plain_rec,
            "startOverCodex": so_rec,
            "rewindOpencode": oc_rec,
        }),
    );
}

async fn run_stop_during_codex_resume(env: &RecordEnv, start_over: bool) -> (bool, Value) {
    let sess = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        if start_over {
            "before start over stop"
        } else {
            "stop plain"
        },
        StreamStartOpts {
            harness: Some(Harness::Codex),
            ..Default::default()
        },
    )
    .await
    .expect("create codex session");
    let _ = env.client.kill_session(sess.id.clone()).await;
    codex_lead_stub::set_control(&env.sandbox, "start-hold");
    let c = env.client.clone();
    let sid = sess.id.clone();
    let handle = tokio::spawn(async move {
        if start_over {
            rewind_session(&c, &sid, 1).await
        } else {
            match c.resume_session_stream(sid, None, None, None, None).await {
                Ok(_) => json!({ "ok": true }),
                Err(e) => json!({ "code": e.code }),
            }
        }
    });
    let held = eventually(IO, || codex_lead_stub::is_starting(&env.sandbox)).await;
    assert!(held, "codex reached start-hold");
    let _ = env.client.kill_session(sess.id.clone()).await;
    codex_lead_stub::clear_control(&env.sandbox, "start-hold");
    let _ = std::fs::remove_file(env.sandbox.root.join("codex-control").join("starting"));
    let err = handle.await.expect("join codex task");
    let ok = err["code"] == json!("session_stopped") || err["refused"] == json!("session_stopped");
    let rec = env.scrub(json!({
        "error": err,
        "db": db_session_state(&env.sandbox, &sess.id),
        "leftover": leftover_dirs(&env.sandbox, &sess.id),
    }));
    (ok, rec)
}

async fn run_stop_during_opencode_rewind(env: &RecordEnv) -> (bool, Value) {
    let oc_sess = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "oc turn one",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some("opencode/stub-free".into()),
            ..Default::default()
        },
    )
    .await
    .expect("oc turn 1");
    let _ = env.client.kill_session(oc_sess.id.clone()).await;
    resume_and_complete(&env.client, &oc_sess.id, "oc turn two")
        .await
        .expect("oc turn 2");
    let _ = env.client.kill_session(oc_sess.id.clone()).await;

    let oc_pid = env
        .client
        .list_sessions(env.workstream.clone())
        .await
        .expect("list sessions")
        .into_iter()
        .find(|s| s.id == oc_sess.id)
        .and_then(|s| s.provider_session_id)
        .expect("oc provider_session_id");

    launch_capture::set_flag(&env.sandbox, "opencode-hold-after-revert", "1");
    let held_file = env
        .sandbox
        .root
        .join("launch-record")
        .join("opencode-held-after-revert");
    let _ = std::fs::remove_file(&held_file);
    let c = env.client.clone();
    let oc_sid = oc_sess.id.clone();
    let oc_resuming = tokio::spawn(async move { rewind_session(&c, &oc_sid, 2).await });
    let oc_held = eventually(IO, || held_file.is_file()).await;
    assert!(oc_held, "opencode paused right after revert");
    let _ = env.client.kill_session(oc_sess.id.clone()).await;
    launch_capture::clear_flag(&env.sandbox, "opencode-hold-after-revert");
    let _ = std::fs::remove_file(&held_file);
    let oc_err = oc_resuming.await.expect("join oc rewind");
    let oc_file = env
        .sandbox
        .app_data
        .join("opencode")
        .join("opencode-stub")
        .join("sessions")
        .join(format!("{oc_pid}.json"));
    let oc_prompts_remaining = std::fs::read_to_string(&oc_file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["prompts"].as_array().map(Vec::len));
    let ok = oc_err["refused"] == json!("session_stopped") && oc_prompts_remaining == Some(1);
    let rec = env.scrub(json!({
        "error": oc_err,
        "db": db_session_state(&env.sandbox, &oc_sess.id),
        "opencodePromptsRemaining": oc_prompts_remaining,
    }));
    (ok, rec)
}
