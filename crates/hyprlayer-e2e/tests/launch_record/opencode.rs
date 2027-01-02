use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::{Journey, Value, goal_stub, json, launch_capture};
use hyprlayer_server::streams::StreamStartOpts;

use super::support::{
    AgentFixtures, MODES, RecordEnv, STAGES, clear_provider_session_id, compact_http_in,
    record_mode_switch, resume_and_complete, rewind_session, run_goal_with_budget_and_validate,
    start_and_complete,
};

const GOLDEN: &str = "launch_record_opencode";
const MODEL: &str = "opencode/stub-free";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode() {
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
    record_agents(&env, &mut j, &agents, &base).await;
    record_goal(&env, &mut j, &base).await;
    record_mode_switch_step(&env, &mut j, &agents, &base).await;

    j.finish();
}

async fn run_one(env: &RecordEnv, stage: Stage, opts: StreamStartOpts) -> Value {
    launch_capture::clear_http(&env.sandbox);
    match start_and_complete(&env.client, &env.workstream, stage, "hello opencode", opts).await {
        Ok(session) => {
            let _ = env.client.kill_session(session.id).await;
            env.scrub(json!({ "http": launch_capture::read_http(&env.sandbox) }))
        }
        Err(e) => env.scrub(json!({ "refused": { "code": e.code, "message": e.message } })),
    }
}

async fn record_modes(env: &RecordEnv, j: &mut Journey) -> Value {
    j.step("opencode shared server and permission modes in general stage");
    let mut map = serde_json::Map::new();
    let mut base = Value::Null;
    for mode in MODES {
        let rec = run_one(
            env,
            Stage::General,
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some(MODEL.into()),
                permission_mode: Some(mode),
                ..Default::default()
            },
        )
        .await;
        let stored = if base.is_null() {
            base = rec["http"].clone();
            rec
        } else {
            compact_http_in(&base, rec)
        };
        map.insert(mode.as_str().into(), stored);
    }
    let server_launch = env.scrub(json!(launch_capture::read_launches(
        &env.sandbox,
        "opencode-server"
    )));
    j.guard(
        "recorded shared opencode server and all 6 permission modes",
        map.len() == MODES.len() && !base.is_null(),
        json!({ "server": server_launch, "modes": Value::Object(map) }),
    );
    base
}

async fn record_stages(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("opencode stages in each stage default mode");
    let mut map = serde_json::Map::new();
    for stage in STAGES {
        let rec = run_one(
            env,
            stage,
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some(MODEL.into()),
                ..Default::default()
            },
        )
        .await;
        map.insert(stage.as_str().into(), compact_http_in(base, rec));
    }
    j.guard(
        "recorded all 8 stages on opencode",
        map.len() == STAGES.len(),
        Value::Object(map),
    );
}

async fn record_resumes(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("opencode resume, rewind, start over, and missing id");
    let s = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "turn one",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some(MODEL.into()),
            ..Default::default()
        },
    )
    .await
    .expect("initial opencode session");
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_http(&env.sandbox);
    resume_and_complete(&env.client, &s.id, "turn two")
        .await
        .expect("normal resume");
    let resumed = compact_http_in(
        base,
        env.scrub(json!({ "http": launch_capture::read_http(&env.sandbox) })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_http(&env.sandbox);
    let rewound_mid = rewind_session(&env.client, &s.id, 2).await;
    resume_and_complete(&env.client, &s.id, "turn two replacement")
        .await
        .expect("resume after rewind");
    let after_rewind = compact_http_in(
        base,
        env.scrub(json!({
            "rewind": rewound_mid,
            "http": launch_capture::read_http(&env.sandbox),
        })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    launch_capture::clear_http(&env.sandbox);
    let rewound_all = rewind_session(&env.client, &s.id, 1).await;
    resume_and_complete(&env.client, &s.id, "started over")
        .await
        .expect("resume started over");
    let started_over = compact_http_in(
        base,
        env.scrub(json!({
            "rewind": rewound_all,
            "http": launch_capture::read_http(&env.sandbox),
        })),
    );
    let _ = env.client.kill_session(s.id.clone()).await;

    let s2 = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "before missing id",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some(MODEL.into()),
            ..Default::default()
        },
    )
    .await
    .expect("session for missing id");
    let _ = env.client.kill_session(s2.id.clone()).await;
    clear_provider_session_id(&env.sandbox, &s2.id);
    launch_capture::clear_http(&env.sandbox);
    resume_and_complete(&env.client, &s2.id, "after missing id")
        .await
        .expect("resume with missing id");
    let missing_id = compact_http_in(
        base,
        env.scrub(json!({ "http": launch_capture::read_http(&env.sandbox) })),
    );
    let _ = env.client.kill_session(s2.id.clone()).await;

    j.guard(
        "recorded all 4 resume variants on opencode",
        true,
        json!({
            "resumed": resumed,
            "afterRewind": after_rewind,
            "startedOver": started_over,
            "missingId": missing_id,
        }),
    );
}

async fn record_agents(env: &RecordEnv, j: &mut Journey, agents: &AgentFixtures, base: &Value) {
    j.step("opencode configured and protected agents");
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
                harness: Some(Harness::Opencode),
                model: Some(MODEL.into()),
                agent_key: Some(key.clone()),
                ..Default::default()
            },
        )
        .await;
        map.insert(name.into(), compact_http_in(base, rec));
    }
    let resumed_rules_sess = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "rules before resume",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some(MODEL.into()),
            agent_key: Some(agents.rules_key.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("start opencode rules for resume");
    let _ = env.client.kill_session(resumed_rules_sess.id.clone()).await;
    launch_capture::clear_http(&env.sandbox);
    resume_and_complete(&env.client, &resumed_rules_sess.id, "rules after resume")
        .await
        .expect("resume opencode rules");
    let _ = env.client.kill_session(resumed_rules_sess.id).await;
    map.insert(
        "rulesResumed".into(),
        compact_http_in(
            base,
            env.scrub(json!({ "http": launch_capture::read_http(&env.sandbox) })),
        ),
    );

    j.guard(
        "recorded all agent configurations and resumed permission patch on opencode",
        map.len() == cases.len() + 1,
        Value::Object(map),
    );
}

async fn record_goal(env: &RecordEnv, j: &mut Journey, base: &Value) {
    j.step("opencode goal with budget and report-only validation");
    let rec = compact_http_in(
        base,
        run_goal_with_budget_and_validate(env, Harness::Opencode, Some(MODEL)).await,
    );
    j.guard(
        "recorded goal and validation launch on opencode",
        rec["done"] == json!(true),
        rec,
    );
}

async fn record_mode_switch_step(
    env: &RecordEnv,
    j: &mut Journey,
    agents: &AgentFixtures,
    base: &Value,
) {
    j.step("opencode permission mode switch in place and with relaunch");
    let rec = record_mode_switch(
        env,
        Harness::Opencode,
        Some(MODEL),
        Some(&agents.rules_key),
        base,
    )
    .await;
    j.guard("recorded opencode permission mode switch", true, rec);
}
