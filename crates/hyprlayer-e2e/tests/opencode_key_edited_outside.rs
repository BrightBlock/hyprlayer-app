//! An API key added, replaced or removed in OpenCode's `auth.json` outside the app reaches
//! hyprlayer's own OpenCode server without restarting hyprlayer-server.
#![cfg(unix)] // windows: not yet ported: its stub agents are `#!/bin/sh` scripts

use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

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

    j.finish();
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
