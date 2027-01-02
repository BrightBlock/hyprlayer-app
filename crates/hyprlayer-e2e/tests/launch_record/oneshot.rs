use std::collections::BTreeMap;

use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::agent_stub::update_settings;
use hyprlayer_e2e::{Journey, Request, Value, eventually, goal_stub, json, launch_capture};
use hyprlayer_server::streams::StreamStartOpts;

use super::diff::diff_against;
use super::support::{IO, RecordEnv, start_and_complete};

const GOLDEN: &str = match cfg!(windows) {
    true => "launch_record_oneshot_windows",
    false => "launch_record_oneshot_unix",
};

const PROVIDERS: [(Harness, &str, &str); 4] = [
    (Harness::Claude, "claude:haiku", "claude-oneshot"),
    (Harness::Codex, "codex:gpt-5.4", "codex"),
    (
        Harness::Opencode,
        "opencode:opencode/stub-free",
        "opencode-server",
    ),
    (
        Harness::Antigravity,
        "antigravity:gemini-4-neon-low",
        "antigravity",
    ),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oneshot() {
    let (env, mut j) = RecordEnv::start(GOLDEN).await;
    goal_stub::control(
        &env.sandbox,
        "validation-summary",
        r#"{"verdict":"pass","summary":"All checks passed","issues":[]}"#,
    );

    let source_session = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "count the widgets in README.md",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            ..Default::default()
        },
    )
    .await
    .expect("create source session for recaps");
    let _ = env.client.kill_session(source_session.id.clone()).await;

    let bases = record_titles(&env, &mut j).await;
    record_summaries(&env, &mut j, &source_session.id, &bases).await;

    j.finish();
}

async fn record_titles(env: &RecordEnv, j: &mut Journey) -> BTreeMap<&'static str, Value> {
    j.step("one-shot titles on all four providers");
    let mut out = serde_json::Map::new();
    let mut bases = BTreeMap::new();
    for (provider, tag, capture_key) in PROVIDERS {
        let tag_owned = tag.to_string();
        update_settings(j, &env.client, move |s| {
            s.tab_titles.enabled = true;
            s.tab_titles.model = Some(tag_owned.clone());
        })
        .await;

        launch_capture::clear_records(&env.sandbox, capture_key);
        launch_capture::clear_records(&env.sandbox, "antigravity-clean");
        launch_capture::clear_http(&env.sandbox);

        let host_harness = match provider {
            Harness::Claude => Harness::Codex,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => Harness::Claude,
        };
        let sess = start_and_complete(
            &env.client,
            &env.workstream,
            Stage::General,
            "Fix login redirect loop in oauth callback",
            StreamStartOpts {
                harness: Some(host_harness),
                ..Default::default()
            },
        )
        .await
        .expect("start host session for title");

        let captured = env.scrub(wait_oneshot_capture(env, provider, capture_key).await);
        let _ = env.client.kill_session(sess.id).await;
        bases.insert(provider.as_str(), captured.clone());
        out.insert(provider.as_str().into(), captured);
    }

    update_settings(j, &env.client, |s| {
        s.tab_titles.enabled = false;
        s.tab_titles.model = None;
    })
    .await;

    j.guard(
        "recorded one-shot title generation on all four providers",
        out.len() == PROVIDERS.len(),
        Value::Object(out),
    );
    bases
}

async fn record_summaries(
    env: &RecordEnv,
    j: &mut Journey,
    source_session_id: &str,
    bases: &BTreeMap<&'static str, Value>,
) {
    j.step("one-shot summaries (recap and validation summary) on all four providers");
    let mut out = serde_json::Map::new();
    for (provider, tag, capture_key) in PROVIDERS {
        let tag_owned = tag.to_string();
        update_settings(j, &env.client, move |s| {
            s.recaps.enabled = true;
            s.tab_titles.model = Some(tag_owned.clone());
        })
        .await;

        launch_capture::clear_records(&env.sandbox, capture_key);
        launch_capture::clear_records(&env.sandbox, "antigravity-clean");
        launch_capture::clear_http(&env.sandbox);

        let reply = env
            .client
            .call(Request::RecapSession {
                session_id: source_session_id.to_string(),
            })
            .await
            .expect("recap_session");

        let captured = env.scrub(read_oneshot_capture(env, provider, capture_key));
        let diff = diff_against(&bases[provider.as_str()], &captured);
        out.insert(
            provider.as_str().into(),
            json!({
                "reply": env.scrub(json!(reply)),
                "capture": diff,
            }),
        );
    }

    launch_capture::clear_records(&env.sandbox, "claude-oneshot");
    let val_reply = env
        .client
        .call(Request::SummarizeValidationReport {
            report: "## Verdict\nAll checks passed.\n".into(),
        })
        .await
        .expect("summarize_validation_report");
    let val_capture = env.scrub(read_oneshot_capture(env, Harness::Claude, "claude-oneshot"));
    let val_diff = diff_against(&bases["claude"], &val_capture);
    out.insert(
        "validationSummaryClaude".into(),
        json!({
            "reply": env.scrub(json!(val_reply)),
            "capture": val_diff,
        }),
    );

    j.guard(
        "recorded one-shot summaries on all four providers and validation summary on claude",
        out.len() == PROVIDERS.len() + 1,
        Value::Object(out),
    );
}

async fn wait_oneshot_capture(env: &RecordEnv, provider: Harness, capture_key: &str) -> Value {
    let ok = eventually(IO, || match provider {
        Harness::Opencode => launch_capture::read_http(&env.sandbox)
            .iter()
            .any(|req| req["method"] == "DELETE"),
        Harness::Antigravity => {
            !launch_capture::read_launches(&env.sandbox, capture_key).is_empty()
                && !launch_capture::read_launches(&env.sandbox, "antigravity-clean").is_empty()
        }
        Harness::Claude | Harness::Codex => {
            !launch_capture::read_launches(&env.sandbox, capture_key).is_empty()
        }
    })
    .await;
    assert!(ok, "one-shot capture completed for {}", provider.as_str());
    read_oneshot_capture(env, provider, capture_key)
}

fn read_oneshot_capture(env: &RecordEnv, provider: Harness, capture_key: &str) -> Value {
    match provider {
        Harness::Opencode => json!({
            "http": launch_capture::read_http(&env.sandbox),
        }),
        Harness::Antigravity => json!({
            "launches": launch_capture::read_launches(&env.sandbox, capture_key),
            "cleanup": launch_capture::read_launches(&env.sandbox, "antigravity-clean"),
        }),
        Harness::Claude | Harness::Codex => json!({
            "launches": launch_capture::read_launches(&env.sandbox, capture_key),
        }),
    }
}
