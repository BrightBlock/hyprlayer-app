use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::{Journey, Request, Value, goal_stub, json, launch_capture};
use hyprlayer_server::streams::StreamStartOpts;

use super::support::{
    AgentFixtures, MODES, RecordEnv, STAGES, clear_provider_session_id, compact_launches_in,
    kill_and_wait_inactive, leftover_dirs, record_mode_switch, resume_and_complete, rewind_session,
    run_goal_with_budget_and_validate, start_and_complete, wait_lead_turns,
};

const GOLDEN: &str = if cfg!(target_os = "macos") {
    "launch_record_claude_macos"
} else if cfg!(target_os = "linux") {
    "launch_record_claude_linux"
} else {
    "launch_record_claude_windows"
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude() {
    let (env, mut j) = RecordEnv::start(GOLDEN).await;
    let agents = env.install_agents(&mut j).await;
    goal_stub::control(
        &env.sandbox,
        "validation-summary",
        r#"{"verdict":"pass","summary":"ok","issues":[]}"#,
    );

    let base = record_modes(&env, &mut j).await;
    record_stages(&env, &mut j, &base).await;
    record_resumes(&env, &mut j, &base).await;
    record_lead(&env, &mut j, &base).await;
    record_agents(&env, &mut j, &agents, &base).await;
    record_goal(&env, &mut j, &base).await;
    record_mode_switch_step(&env, &mut j, &base).await;

    j.finish();
}

async fn run_one(env: &RecordEnv, stage: Stage, opts: StreamStartOpts) -> Value {
    launch_capture::clear_records(&env.sandbox, "claude");
    match start_and_complete(&env.client, &env.workstream, stage, "hello claude", opts).await {
        Ok(session) => {
            let _ = env.client.kill_session(session.id).await;
            env.scrub(json!({ "launches": launch_capture::read_launches(&env.sandbox, "claude") }))
        }
        Err(e) => env.scrub(json!({ "refused": { "code": e.code, "message": e.message } })),
    }
}

async fn record_modes(env: &RecordEnv, j: &mut Journey) -> Value {
    j.step("claude permission modes in general stage");
    let mut map = serde_json::Map::new();
    let mut base = Value::Null;
    for mode in MODES {
        let rec = run_one(
            env,
            Stage::General,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(mode),
                ..Default::default()
            },
        )
        .await;
        let stored = if base.is_null() {
            base = rec["launches"][0].clone();
            rec
        } else {
            compact_launches_in(&base, rec)
        };
        map.insert(mode.as_str().into(), stored);
    }
    j.guard(
        "recorded all 6 permission modes on claude",
        map.len() == MODES.len() && !base.is_null(),
        Value::Object(map),
    );
    base
}

async fn record_stages(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("claude stages in each stage default mode");
    let mut map = serde_json::Map::new();
    for stage in STAGES {
        let rec = run_one(
            env,
            stage,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await;
        map.insert(stage.as_str().into(), compact_launches_in(base, rec));
    }
    j.guard(
        "recorded all 8 stages on claude",
        map.len() == STAGES.len(),
        Value::Object(map),
    );
}

async fn record_resumes(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("claude resume, rewind, start over, and missing id");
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
    .expect("initial claude session");
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "claude");
    resume_and_complete(&env.client, &s.id, "turn two")
        .await
        .expect("normal resume");
    let resumed = compact_launches_in(
        base,
        env.scrub(json!({
            "launches": launch_capture::read_launches(&env.sandbox, "claude"),
        })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "claude");
    let rewound_mid = rewind_session(&env.client, &s.id, 2).await;
    resume_and_complete(&env.client, &s.id, "turn two replacement")
        .await
        .expect("resume after rewind");
    let after_rewind = compact_launches_in(
        base,
        env.scrub(json!({
            "rewind": rewound_mid,
            "launches": launch_capture::read_launches(&env.sandbox, "claude"),
        })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "claude");
    let rewound_all = rewind_session(&env.client, &s.id, 1).await;
    resume_and_complete(&env.client, &s.id, "started over")
        .await
        .expect("resume started over");
    let started_over = compact_launches_in(
        base,
        env.scrub(json!({
            "rewind": rewound_all,
            "leftover": leftover_dirs(&env.sandbox, &s.id),
            "launches": launch_capture::read_launches(&env.sandbox, "claude"),
        })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    let s2 = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "before missing id",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            ..Default::default()
        },
    )
    .await
    .expect("session for missing id");
    let _ = env.client.kill_session(s2.id.clone()).await;
    clear_provider_session_id(&env.sandbox, &s2.id);
    remove_claude_transcript(&env.sandbox, &s2.id);
    launch_capture::clear_records(&env.sandbox, "claude");
    resume_and_complete(&env.client, &s2.id, "after missing id")
        .await
        .expect("resume with missing id");
    let missing_id = compact_launches_in(
        base,
        env.scrub(json!({
            "launches": launch_capture::read_launches(&env.sandbox, "claude"),
        })),
    );
    let _ = env.client.kill_session(s2.id.clone()).await;

    j.guard(
        "recorded all 4 resume variants on claude",
        true,
        json!({
            "resumed": resumed,
            "afterRewind": after_rewind,
            "startedOver": started_over,
            "missingId": missing_id,
        }),
    );
}

fn remove_claude_transcript(sandbox: &hyprlayer_e2e::Sandbox, session_id: &str) {
    let projects = sandbox.home.join(".claude").join("projects");
    if let Ok(dirs) = std::fs::read_dir(projects) {
        for dir in dirs.flatten() {
            let _ = std::fs::remove_file(dir.path().join(format!("{session_id}.jsonl")));
        }
    }
}

async fn record_lead(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("claude lead new and resumed");
    launch_capture::clear_records(&env.sandbox, "claude");
    let first = j
        .call(
            &env.client,
            Request::MessageLead {
                project_path: env.project.clone(),
                text: "lead hello".into(),
            },
        )
        .await
        .expect("start claude lead");
    let lead_id = first.as_str().expect("lead session id").to_string();
    wait_lead_turns(env, &lead_id, 1).await;
    let fresh_raw = env.scrub(json!({
        "launches": launch_capture::read_launches(&env.sandbox, "claude"),
    }));
    let fresh = compact_launches_in(base, fresh_raw.clone());
    kill_and_wait_inactive(env, &lead_id).await;

    launch_capture::clear_records(&env.sandbox, "claude");
    j.call(
        &env.client,
        Request::MessageLead {
            project_path: env.project.clone(),
            text: "lead again".into(),
        },
    )
    .await
    .expect("resume claude lead");
    wait_lead_turns(env, &lead_id, 2).await;
    let lead_base = fresh_raw["launches"]
        .get(0)
        .filter(|v| !v.is_null())
        .unwrap_or(base);
    let resumed = compact_launches_in(
        lead_base,
        env.scrub(json!({
            "launches": launch_capture::read_launches(&env.sandbox, "claude"),
        })),
    );
    kill_and_wait_inactive(env, &lead_id).await;

    let both_recorded = fresh["launches"].as_array().is_some_and(|a| !a.is_empty())
        && resumed["launches"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
    j.guard(
        "recorded new and resumed claude lead",
        both_recorded,
        json!({ "new": fresh, "resumedDiffFromNew": resumed }),
    );
}

async fn record_agents(env: &RecordEnv, j: &mut Journey, agents: &AgentFixtures, base: &Value) {
    j.step("claude configured and protected agents");
    let cases = [
        ("toolList", &agents.tools_key),
        ("rules", &agents.rules_key),
        ("networkOff", &agents.offline_key),
        ("confined", &agents.confined_key),
    ];
    let mut map = serde_json::Map::new();
    for (name, key) in cases {
        let rec = run_one(
            env,
            Stage::General,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(key.clone()),
                ..Default::default()
            },
        )
        .await;
        map.insert(name.into(), compact_launches_in(base, rec));
    }
    j.guard(
        "recorded all 4 agent configurations on claude",
        map.len() == cases.len(),
        Value::Object(map),
    );
}

async fn record_goal(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("claude goal with budget, report only, and extra tools");
    let rec = compact_launches_in(
        base,
        run_goal_with_budget_and_validate(env, Harness::Claude, None).await,
    );
    j.guard(
        "recorded budget, report-only, and extra tool rules on claude",
        rec["done"] == json!(true),
        rec,
    );
}

async fn record_mode_switch_step(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("claude permission mode switch in place and with relaunch");
    let rec = record_mode_switch(env, Harness::Claude, None, None, base).await;
    j.guard("recorded claude permission mode switch", true, rec);
}
