//! The codex stand-in for Lead scenarios; `codex_lead_stub` documents it.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const THREAD: &str = "codex-lead-thread";
const HASH: &str = "sha256:stub-guard";
const KEY: &str = "stub:pre_tool_use:0";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => println!("codex-cli 0.174.0"),
        Some("app-server") => app_server(&args),
        Some("exec") => println!(r#"{{"type":"thread.started","thread_id":"minted-thread-e2e"}}"#),
        _ => {}
    }
}

fn root() -> PathBuf {
    let exe = std::env::current_exe().expect("the stub's own path");
    exe.parent()
        .and_then(Path::parent)
        .expect("the sandbox root")
        .to_path_buf()
}

/// The value a `-c <key>=<toml>` pair gave `key`.
fn config(args: &[String], key: &str) -> Option<toml::Value> {
    args.iter().find_map(|arg| {
        let value = arg.strip_prefix(key)?.strip_prefix('=')?;
        let table: toml::Table = toml::from_str(&format!("v={value}")).ok()?;
        table.get("v").cloned()
    })
}

fn append(path: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn app_server(args: &[String]) {
    let session = std::env::var("HYPRLAYER_SESSION_ID").unwrap_or_else(|_| "app-server".into());
    let dir = root().join("agent-control").join(session);
    let _ = fs::create_dir_all(&dir);
    record_launch(&dir, args);
    let guard = config(args, "hooks.PreToolUse").and_then(|hooks| {
        Some(
            hooks
                .get(0)?
                .get("hooks")?
                .get(0)?
                .get("command")?
                .as_str()?
                .to_string(),
        )
    });
    let roots: Vec<String> = config(args, "permissions.hyprlayer-lead.filesystem")
        .and_then(|fs| fs.as_table().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, access)| access.as_str() == Some("write"))
        .map(|(path, _)| path)
        .collect();
    // As codex does, `$TMPDIR` counts as excluded only while the profile does not write it.
    let tmpdir_excluded = std::env::var("TMPDIR").map_or(true, |dir| !roots.contains(&dir));
    let mut trusted = false;
    let mut turns = 0;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        append(&dir.join("requests.log"), &line);
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (Some(id), Some(method)) = (request.get("id"), request["method"].as_str()) else {
            continue;
        };
        let result = match method {
            "hooks/list" => json!({ "data": [{ "hooks": guard.iter().map(|command| json!({
                "source": "sessionFlags",
                "eventName": "preToolUse",
                "handlerType": "command",
                "command": command,
                "matcher": "Bash|apply_patch",
                "enabled": true,
                "key": KEY,
                "currentHash": HASH,
                "trustStatus": if trusted { "trusted" } else { "untrusted" },
            })).collect::<Vec<_>>() }] }),
            "thread/start" | "thread/resume" => {
                let given = &request["params"]["config"]["hooks.state"][KEY]["trusted_hash"];
                trusted = given == HASH && !root().join("codex-control").join("distrust").exists();
                json!({
                    "thread": { "id": THREAD },
                    "model": "stub-model",
                    "approvalPolicy": request["params"]["approvalPolicy"],
                    "activePermissionProfile": { "id": "hyprlayer-lead" },
                    "sandbox": {
                        "type": "workspaceWrite",
                        "writableRoots": roots,
                        "networkAccess": true,
                        "excludeTmpdirEnvVar": tmpdir_excluded,
                        "excludeSlashTmp": true,
                    },
                })
            }
            "turn/start" => {
                turns += 1;
                json!({ "turn": { "id": format!("turn-{turns}") } })
            }
            _ => json!({}),
        };
        emit(&json!({ "id": id, "result": result }));
        if method == "turn/start" {
            turn(turns, &request["params"]);
        }
    }
}

fn turn(n: u32, params: &Value) {
    let turn = format!("turn-{n}");
    let notify = |method: &str, extra: Value| {
        let mut params = json!({ "threadId": THREAD, "turnId": turn });
        if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            params.extend(extra.clone());
        }
        emit(&json!({ "method": method, "params": params }));
    };
    notify("turn/started", json!({ "turn": { "id": turn } }));
    notify(
        "item/completed",
        json!({ "item": {
            "type": "userMessage",
            "id": format!("user-{n}"),
            "clientId": params["clientUserMessageId"],
            "content": params["input"],
        } }),
    );
    notify(
        "item/completed",
        json!({ "item": {
            "type": "agentMessage",
            "id": format!("reply-{n}"),
            "text": format!("codex lead heard turn {n}"),
        } }),
    );
    notify(
        "thread/tokenUsage/updated",
        json!({ "tokenUsage": {
            "total": { "inputTokens": 40_067, "cachedInputTokens": 17_061, "outputTokens": 632, "reasoningOutputTokens": 22, "totalTokens": 40_699 },
            "last": { "inputTokens": 23_003, "cachedInputTokens": 17_061, "outputTokens": 627, "reasoningOutputTokens": 22, "totalTokens": 23_630 },
            "modelContextWindow": 258_400,
        } }),
    );
    notify(
        "turn/completed",
        json!({ "turn": { "id": turn, "status": "completed" } }),
    );
}

fn record_launch(dir: &Path, args: &[String]) {
    let home = std::env::var("CODEX_HOME").unwrap_or_default();
    let mut entries: Vec<Value> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            json!({
                "name": entry.file_name().to_string_lossy(),
                "link": entry.file_type().is_ok_and(|kind| kind.is_symlink()),
            })
        })
        .collect();
    entries.sort_by_key(Value::to_string);
    let launch = json!({
        "argv": args,
        "codexHome": home,
        "home": entries,
        "tmpdir": std::env::var("TMPDIR").unwrap_or_default(),
    });
    append(&dir.join("launches.jsonl"), &launch.to_string());
    let env: String = std::env::vars()
        .filter(|(key, _)| key.starts_with("HYPRLAYER_"))
        .map(|(key, value)| format!("{key}={value}\n"))
        .collect();
    let _ = fs::write(dir.join("env"), env);
}

fn emit(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
