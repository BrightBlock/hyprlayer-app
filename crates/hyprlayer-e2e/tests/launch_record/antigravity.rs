use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::{Journey, Value, goal_stub, json, launch_capture};
use hyprlayer_server::streams::StreamStartOpts;

use super::support::{
    AgentFixtures, MODES, RecordEnv, STAGES, clear_provider_session_id, resume_and_complete,
    rewind_session, run_goal_with_budget_and_validate, start_and_complete,
};

const GOLDEN: &str = match cfg!(windows) {
    true => "launch_record_antigravity_windows",
    false => "launch_record_antigravity_unix",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity() {
    let (env, mut j) = RecordEnv::start(GOLDEN).await;
    let agents = env.install_agents(&mut j).await;
    goal_stub::control(
        &env.sandbox,
        "validation-summary",
        r#"{"verdict":"pass","summary":"ok","issues":[]}"#,
    );

    record_modes(&env, &mut j).await;
    record_stages(&env, &mut j).await;
    record_resumes(&env, &mut j).await;
    record_agents(&env, &mut j, &agents).await;
    record_goal(&env, &mut j).await;

    j.finish();
}

async fn run_one(env: &RecordEnv, stage: Stage, opts: StreamStartOpts) -> Value {
    launch_capture::clear_records(&env.sandbox, "antigravity");
    match start_and_complete(&env.client, &env.workstream, stage, "hello agy", opts).await {
        Ok(session) => {
            let _ = env.client.kill_session(session.id).await;
            env.scrub(
                json!({ "launches": launch_capture::read_launches(&env.sandbox, "antigravity") }),
            )
        }
        Err(e) => env.scrub(json!({ "refused": { "code": e.code, "message": e.message } })),
    }
}

async fn record_modes(env: &RecordEnv, j: &mut Journey) {
    j.step("antigravity permission modes in general stage");
    let mut map = serde_json::Map::new();
    for mode in MODES {
        let rec = run_one(
            env,
            Stage::General,
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(mode),
                ..Default::default()
            },
        )
        .await;
        map.insert(mode.as_str().into(), rec);
    }
    j.guard(
        "recorded all 6 permission modes on antigravity",
        map.len() == MODES.len(),
        Value::Object(map),
    );
}

async fn record_stages(env: &RecordEnv, j: &mut Journey) {
    j.step("antigravity stages in each stage default mode");
    let mut map = serde_json::Map::new();
    for stage in STAGES {
        let rec = run_one(
            env,
            stage,
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                ..Default::default()
            },
        )
        .await;
        map.insert(stage.as_str().into(), rec);
    }
    j.guard(
        "recorded all 8 stages on antigravity",
        map.len() == STAGES.len(),
        Value::Object(map),
    );
}

async fn record_resumes(env: &RecordEnv, j: &mut Journey) {
    j.step("antigravity resume, rewind, start over, and missing id");
    let s = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "turn one",
        StreamStartOpts {
            harness: Some(Harness::Antigravity),
            ..Default::default()
        },
    )
    .await
    .expect("initial agy session");
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "antigravity");
    resume_and_complete(&env.client, &s.id, "turn two")
        .await
        .expect("normal resume");
    let resumed = env.scrub(json!({
        "launches": launch_capture::read_launches(&env.sandbox, "antigravity"),
    }));
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "antigravity");
    let rewound_mid = rewind_session(&env.client, &s.id, 2).await;
    resume_and_complete(&env.client, &s.id, "turn two replacement")
        .await
        .expect("resume after rewind");
    let after_rewind = env.scrub(json!({
        "rewind": rewound_mid,
        "launches": launch_capture::read_launches(&env.sandbox, "antigravity"),
    }));
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_records(&env.sandbox, "antigravity");
    let rewound_all = rewind_session(&env.client, &s.id, 1).await;
    resume_and_complete(&env.client, &s.id, "started over")
        .await
        .expect("resume started over");
    let started_over = env.scrub(json!({
        "rewind": rewound_all,
        "launches": launch_capture::read_launches(&env.sandbox, "antigravity"),
    }));
    let _ = env.client.kill_session(s.id.clone()).await;

    let s2 = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "before missing id",
        StreamStartOpts {
            harness: Some(Harness::Antigravity),
            ..Default::default()
        },
    )
    .await
    .expect("session for missing id");
    let _ = env.client.kill_session(s2.id.clone()).await;
    clear_provider_session_id(&env.sandbox, &s2.id);
    launch_capture::clear_records(&env.sandbox, "antigravity");
    resume_and_complete(&env.client, &s2.id, "after missing id")
        .await
        .expect("resume with missing id");
    let missing_id = env.scrub(json!({
        "launches": launch_capture::read_launches(&env.sandbox, "antigravity"),
    }));
    let _ = env.client.kill_session(s2.id.clone()).await;

    j.guard(
        "recorded all 4 resume variants on antigravity",
        true,
        json!({
            "resumed": resumed,
            "afterRewind": after_rewind,
            "startedOver": started_over,
            "missingId": missing_id,
        }),
    );
}

async fn record_agents(env: &RecordEnv, j: &mut Journey, agents: &AgentFixtures) {
    j.step("antigravity configured and protected agents");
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
                harness: Some(Harness::Antigravity),
                agent_key: Some(key.clone()),
                ..Default::default()
            },
        )
        .await;
        map.insert(name.into(), rec);
    }
    j.guard(
        "recorded all 4 agent configurations on antigravity",
        map.len() == cases.len(),
        Value::Object(map),
    );
}

async fn record_goal(env: &RecordEnv, j: &mut Journey) {
    j.step("antigravity goal with token budget and report-only validation");
    let rec = run_goal_with_budget_and_validate(env, Harness::Antigravity, None).await;
    j.guard(
        "recorded goal and validation launch on antigravity",
        rec["done"] == json!(true),
        rec,
    );
}
