//! An API key added, replaced or removed in OpenCode's `auth.json` outside the app reaches
//! hyprlayer's own OpenCode server without restarting hyprlayer-server.
#![cfg(unix)] // windows: not yet ported: its stub agents are `#!/bin/sh` scripts

use std::time::Duration;

use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_key_edited_outside() {
    let sandbox = Sandbox::new();
    let stub = env!("CARGO_BIN_EXE_opencode_stub");
    sandbox.stage_tool("opencode", &format!("#!/bin/sh\nexec '{stub}' \"$@\"\n"));
    let auth = sandbox.home.join(".local/share/opencode/auth.json");
    std::fs::create_dir_all(auth.parent().expect("auth dir")).expect("create the auth dir");
    let held = sandbox
        .app_data
        .join("opencode/opencode-stub/credentials.json");
    let mut j = Journey::new("opencode_key_edited_outside", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    let edits = [
        (
            "a first key is held",
            json!({ "openai": { "type": "api", "key": "sk-first" } }),
        ),
        (
            "a replaced key reaches OpenCode",
            json!({ "openai": { "type": "api", "key": "sk-second" } }),
        ),
        ("a removed key leaves OpenCode", json!({})),
        (
            "signing back in is seen",
            json!({ "openai": { "type": "api", "key": "sk-third" } }),
        ),
    ];
    for (guard, file) in edits {
        j.step(guard);
        std::fs::write(&auth, file.to_string()).expect("edit auth.json");
        ask_opencode(&mut j, &client).await;
        let keys = held_keys(&held);
        let expected: Vec<&str> = file["openai"]["key"].as_str().into_iter().collect();
        j.guard(guard, keys == expected, json!({ "held": keys }));
    }

    j.step("an already open session moves over before its next message");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "OpenCode keys").await;
    let (session, _, _stream, mut events) = client
        .start_stage_session_stream(
            text(&view, "/item/id"),
            Stage::General,
            "Hello.".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("opencode/stub-free".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$S");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let first = turn_ends(&mut events).await;
    std::fs::write(
        &auth,
        json!({ "openai": { "type": "api", "key": "sk-fourth" } }).to_string(),
    )
    .expect("edit auth.json");
    j.call(
        &client,
        Request::SendUserMessage {
            session_id: session.id.clone(),
            text: "Again.".into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: None,
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
    let second = turn_ends(&mut events).await;
    let keys = held_keys(&held);
    j.guard(
        "its next turn runs with the new key held",
        first && second && keys == ["sk-fourth"],
        json!({ "turns": [first, second], "held": keys }),
    );

    j.finish();
}

async fn turn_ends(events: &mut EventStream<SessionEvent>) -> bool {
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

/// Any request that needs hyprlayer's OpenCode server.
async fn ask_opencode(j: &mut Journey, client: &RpcClient) {
    j.call(client, Request::OpencodeSignInMethods {})
        .await
        .expect("opencode_sign_in_methods");
}

fn held_keys(credentials: &std::path::Path) -> Vec<String> {
    let all: Value = std::fs::read(credentials)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    all.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.pointer("/value/key").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}
