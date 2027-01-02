//! The codex stand-in for Lead scenarios; `codex_lead_stub` documents it.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const THREAD: &str = "codex-lead-thread";
const HASH: &str = "sha256:stub-guard";
const KEY: &str = "stub:pre_tool_use:0";
const APPROVAL: u64 = 9000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => match fs::read_to_string(control("version")) {
            Ok(text) => print!("{text}"),
            Err(_) => println!("codex-cli 0.174.0"),
        },
        Some("--help") => {}
        Some("app-server") if args.get(1).map(String::as_str) == Some("--help") => {}
        Some("app-server") => app_server(&args),
        Some("login") => login(&args),
        Some("exec") => {
            let _ = hyprlayer_e2e::launch_capture::begin_launch(
                &root(),
                "codex-exec",
                &args,
                Some(&home()),
            );
            println!(r#"{{"type":"thread.started","thread_id":"minted-thread-e2e"}}"#);
        }
        _ => {
            let _ = hyprlayer_e2e::launch_capture::begin_launch(
                &root(),
                "codex-terminal",
                &args,
                Some(&home()),
            );
        }
    }
}

fn control(name: &str) -> PathBuf {
    root().join("codex-control").join(name)
}

fn hold_start() {
    if !control("start-hold").exists() {
        return;
    }
    let _ = fs::write(control("starting"), "");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while control("start-hold").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map_or_else(
        || {
            let user = std::env::var_os("HOME").expect("the sandbox's home");
            PathBuf::from(user).join(".codex")
        },
        PathBuf::from,
    )
}

// WHY: like codex, a login ends whatever sign-in its home already reaches before it makes a new one.
fn login(args: &[String]) {
    let auth = home().join("auth.json");
    let held = fs::symlink_metadata(&auth).ok();
    let _ = fs::create_dir_all(root().join("codex-control"));
    append(
        &control("logins.jsonl"),
        &json!({
            "home": home(),
            "argv": args,
            "pid": std::process::id(),
            "ended": held.as_ref().map(|meta| match meta.file_type().is_symlink() {
                true => "through a link",
                false => "its own",
            }),
        })
        .to_string(),
    );
    println!("Starting local login server on http://localhost:1455.");
    let _ = std::io::stdout().flush();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while control("login-hold").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if control("login-fails").exists() {
        println!("Error logging in: Login was not completed");
        std::process::exit(1);
    }
    let _ = fs::remove_file(&auth);
    let _ = fs::remove_file(control("expired"));
    fs::write(&auth, r#"{"stand-in":"the Lead's"}"#).expect("save the login");
    println!("Successfully logged in");
    let _ = std::io::stdout().flush();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while control("login-hold-after-save").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn account() -> Value {
    let account = home()
        .join("auth.json")
        .is_file()
        .then(|| json!({ "type": "chatgpt", "email": "e2e@example.com", "planType": "pro" }));
    json!({ "account": account, "requiresOpenaiAuth": true })
}

fn thread_file(profile_id: &str) -> PathBuf {
    if profile_id == "hyprlayer-agent" {
        return home().join("sessions").join(format!("{THREAD}.jsonl"));
    }
    let name = home().file_name().map(PathBuf::from).unwrap_or_default();
    root().join("codex-control").join("threads").join(name)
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

fn config_file_reviewer(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    table
        .get("approvals_reviewer")
        .and_then(toml::Value::as_str)
        .map(str::to_string)
}

fn configured_reviewer(args: &[String], cwd: Option<&Path>) -> Option<String> {
    config(args, "approvals_reviewer")
        .and_then(|v| v.as_str().map(str::to_string))
        .or_else(|| {
            cwd.and_then(|dir| config_file_reviewer(&dir.join(".codex").join("config.toml")))
        })
        .or_else(|| config_file_reviewer(&home().join("config.toml")))
        .or_else(|| {
            std::env::var("CODEX_STUB_REVIEWER")
                .ok()
                .filter(|v| !v.is_empty())
        })
}

fn configured_mcp_servers(cwd: Option<&Path>) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    let mut paths = vec![home().join("config.toml")];
    if let Some(dir) = cwd {
        paths.push(dir.join(".codex").join("config.toml"));
    }
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(table) = toml::from_str::<toml::Table>(&text) else {
            continue;
        };
        let Some(servers) = table.get("mcp_servers").and_then(toml::Value::as_table) else {
            continue;
        };
        for (name, val) in servers {
            if let Ok(json_val) = serde_json::to_value(val) {
                out.insert(name.clone(), json_val);
            }
        }
    }
    out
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
    let capture =
        hyprlayer_e2e::launch_capture::begin_launch(&root(), "codex", args, Some(&home()));
    if control("exit-early").exists() {
        std::process::exit(1);
    }
    let profile_id = config(args, "default_permissions")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "hyprlayer-lead".into());
    let (guard, guard_matcher) = config(args, "hooks.PreToolUse")
        .and_then(|hooks| {
            let entry = hooks.get(0)?;
            let matcher = entry
                .get("matcher")
                .and_then(|m| m.as_str())
                .unwrap_or("Bash|apply_patch")
                .to_string();
            let command = entry
                .get("hooks")?
                .get(0)?
                .get("command")?
                .as_str()?
                .to_string();
            Some((Some(command), matcher))
        })
        .unwrap_or((None, "Bash|apply_patch".into()));
    let fs_table = config(args, &format!("permissions.{profile_id}.filesystem"))
        .and_then(|fs| fs.as_table().cloned())
        .unwrap_or_default();
    let has_root_write = fs_table.get(":root").and_then(toml::Value::as_str) == Some("write");
    let has_non_root_entries = fs_table.keys().any(|k| k != ":root");
    let has_special_tmpdir = fs_table.get(":tmpdir").and_then(toml::Value::as_str) == Some("write");
    let has_special_slash_tmp =
        fs_table.get(":slash_tmp").and_then(toml::Value::as_str) == Some("write");
    let roots: Vec<String> = fs_table
        .into_iter()
        .filter(|(k, access)| {
            access.as_str() == Some("write") && !matches!(k.as_str(), ":tmpdir" | ":slash_tmp")
        })
        .map(|(path, _)| if path == ":root" { "/".into() } else { path })
        .collect();
    let network_access = config(args, &format!("permissions.{profile_id}.network.enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    // As codex does, `$TMPDIR` counts as excluded only while the profile does not write it.
    let tmpdir_excluded =
        !has_special_tmpdir && std::env::var("TMPDIR").map_or(true, |dir| !roots.contains(&dir));
    let slash_tmp_excluded = !has_special_slash_tmp;
    let mut trusted = false;
    let mut turns = 0;
    let mut recorded_first_turn = false;
    let mut held: Option<(Turn, Held)> = None;
    let mut active_reviewer = "user".to_string();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        append(&dir.join("requests.log"), &line);
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(handle) = &capture
            && let Some(method) = request["method"].as_str()
        {
            let keep = matches!(
                method,
                "initialize"
                    | "account/read"
                    | "config/read"
                    | "configRequirements/read"
                    | "hooks/list"
                    | "thread/start"
                    | "thread/resume"
                    | "thread/fork"
                    | "thread/turns/list"
                    | "thread/rollback"
            ) || (method == "turn/start" && !recorded_first_turn);
            if keep {
                if method == "turn/start" {
                    recorded_first_turn = true;
                }
                handle.record_message(&request);
            }
        }
        if request.get("method").is_none()
            && request.get("id").and_then(Value::as_u64) == Some(APPROVAL)
            && let Some((turn, Held::ReviewerAsk | Held::AutoHandover)) = held
        {
            held = None;
            turn.approved();
            continue;
        }
        let (Some(id), Some(method)) = (request.get("id"), request["method"].as_str()) else {
            continue;
        };
        if matches!(method, "thread/start" | "thread/resume" | "thread/fork")
            && control("reject-approvals-reviewer").exists()
            && request["params"].get("approvalsReviewer").is_some()
        {
            emit(&json!({ "id": id, "error": {
                "code": -32600,
                "message": "unknown field `approvalsReviewer`",
            } }));
            continue;
        }
        if method == "account/read" && control("probe-fails").exists() {
            emit(&json!({ "id": id, "error": {
                "code": -32000,
                "message": "account probe failed",
            } }));
            continue;
        }
        if method == "config/read" && control("config-read-fails").exists() {
            emit(&json!({ "id": id, "error": {
                "code": -32000,
                "message": "config read failed",
            } }));
            continue;
        }
        if method == "thread/resume" && !thread_file(&profile_id).exists() {
            emit(&json!({ "id": id, "error": {
                "code": -32600,
                "message": format!("no rollout found for thread id {THREAD}"),
            } }));
            continue;
        }
        if method == "thread/rollback"
            && let Ok(then) = fs::read_to_string(control("rewind"))
        {
            held = rewound(id, &then, held, &mut turns);
            continue;
        }
        if method == "thread/rollback" && held.is_some() && control("rewind-refused").exists() {
            emit(&json!({ "id": id, "error": {
                "code": -32600,
                "message": "Cannot rollback while a turn is in progress.",
            } }));
            continue;
        }
        let result = match method {
            "account/read" => account(),
            "config/read" => {
                if let Ok(raw) = fs::read_to_string(control("config-read-bad-shape"))
                    && let Ok(custom) = serde_json::from_str::<Value>(&raw)
                {
                    custom
                } else {
                    let cwd = request["params"]["cwd"].as_str().map(Path::new);
                    let mut cfg = json!({ "approvals_reviewer": configured_reviewer(args, cwd) });
                    let mcp = configured_mcp_servers(cwd);
                    if !mcp.is_empty() {
                        cfg["mcp_servers"] = Value::Object(mcp);
                    }
                    json!({ "config": cfg })
                }
            }
            "configRequirements/read" => {
                let requirements = control("auto-review-required")
                    .exists()
                    .then(|| json!({ "autoReview": { "requiredOnModels": ["gpt-5.4"] } }));
                json!({ "requirements": requirements })
            }
            "hooks/list" => json!({ "data": [{ "hooks": guard.iter().map(|command| json!({
                "source": "sessionFlags",
                "eventName": "preToolUse",
                "handlerType": "command",
                "command": command,
                "matcher": guard_matcher,
                "enabled": true,
                "key": KEY,
                "currentHash": HASH,
                "trustStatus": if trusted { "trusted" } else { "untrusted" },
            })).collect::<Vec<_>>() }] }),
            "thread/start" | "thread/resume" => {
                hold_start();
                let cwd = request["params"]["cwd"].as_str().map(Path::new);
                let mut merged_mcp = configured_mcp_servers(cwd);
                if let Some(overrides) = request
                    .pointer("/params/config/mcp_servers")
                    .and_then(Value::as_object)
                {
                    let mut invalid: Option<String> = None;
                    for (name, val) in overrides {
                        let has_transport =
                            val.get("command").is_some() || val.get("url").is_some();
                        if !has_transport && !merged_mcp.contains_key(name) {
                            invalid = Some(name.clone());
                            break;
                        }
                        if let Some(existing) =
                            merged_mcp.get_mut(name).and_then(Value::as_object_mut)
                            && let Some(patch) = val.as_object()
                        {
                            for (k, v) in patch {
                                existing.insert(k.clone(), v.clone());
                            }
                        } else {
                            merged_mcp.insert(name.clone(), val.clone());
                        }
                    }
                    if let Some(bad) = invalid {
                        emit(&json!({
                            "id": id,
                            "error": {
                                "code": -32600,
                                "message": format!("failed to load configuration: invalid transport\nin `mcp_servers.{bad}`\n"),
                            }
                        }));
                        continue;
                    }
                }
                let _ = fs::write(
                    dir.join("thread-mcp.json"),
                    Value::Object(merged_mcp).to_string(),
                );
                let given = &request["params"]["config"]["hooks.state"][KEY]["trusted_hash"];
                trusted = given == HASH && !control("distrust").exists();
                let thread = thread_file(&profile_id);
                let saved_reviewer = (method == "thread/resume")
                    .then(|| {
                        fs::read_to_string(control("saved-reviewer"))
                            .ok()
                            .or_else(|| fs::read_to_string(&thread).ok())
                    })
                    .flatten()
                    .and_then(|text| text.lines().next().map(str::trim).map(str::to_string))
                    .filter(|s| !s.is_empty());
                let ignore_profile = control("ignore-profile").exists();
                let sandbox = if ignore_profile {
                    json!({
                        "type": "workspaceWrite",
                        "writableRoots": roots,
                        "networkAccess": true,
                        "excludeTmpdirEnvVar": tmpdir_excluded,
                        "excludeSlashTmp": slash_tmp_excluded,
                    })
                } else if roots.is_empty() && !has_special_tmpdir && !has_special_slash_tmp {
                    json!({
                        "type": "readOnly",
                        "networkAccess": network_access,
                    })
                } else if has_root_write && !has_non_root_entries {
                    json!({
                        "type": "externalSandbox",
                        "networkAccess": if network_access { "enabled" } else { "restricted" },
                    })
                } else {
                    json!({
                        "type": "workspaceWrite",
                        "writableRoots": roots,
                        "networkAccess": network_access,
                        "excludeTmpdirEnvVar": tmpdir_excluded,
                        "excludeSlashTmp": slash_tmp_excluded,
                    })
                };
                let cwd = request["params"]["cwd"].as_str().map(Path::new);
                let is_workspace_write = request["params"]["sandbox"].as_str()
                    == Some("workspace-write")
                    || (request["params"].get("sandbox").is_none()
                        && sandbox["type"] == "workspaceWrite");
                let policy = &request["params"]["approvalPolicy"];
                let defaults_auto =
                    (policy == "on-request" || policy.is_object()) && is_workspace_write;
                let reviewer = request["params"]["approvalsReviewer"]
                    .as_str()
                    .map(str::to_string)
                    .or(saved_reviewer)
                    .or_else(|| configured_reviewer(args, cwd))
                    .or_else(|| {
                        control("auto-review-required")
                            .exists()
                            .then(|| "auto_review".into())
                    })
                    .unwrap_or_else(|| {
                        if defaults_auto {
                            "auto_review".into()
                        } else {
                            "user".into()
                        }
                    });
                active_reviewer = reviewer.clone();
                let _ = fs::create_dir_all(thread.parent().expect("the threads dir"));
                let _ = fs::write(&thread, &reviewer);
                let saved_turns = read_saved_turns();
                if method == "thread/start" {
                    write_saved_turns(&[]);
                }
                json!({
                    "thread": {
                        "id": THREAD,
                        "historyMode": "legacy",
                        "turns": if method == "thread/resume" { saved_turns } else { Vec::new() },
                    },
                    "model": "stub-model",
                    "approvalPolicy": request["params"]["approvalPolicy"],
                    "approvalsReviewer": reviewer,
                    "activePermissionProfile": if ignore_profile {
                        Value::Null
                    } else {
                        json!({ "id": profile_id })
                    },
                    "sandbox": sandbox,
                })
            }
            "thread/turns/list" => {
                let mut saved = read_saved_turns();
                saved.reverse();
                json!({ "data": saved, "nextCursor": null })
            }
            "thread/fork" => {
                hold_start();
                let before = request["params"]["beforeTurnId"]
                    .as_str()
                    .unwrap_or_default();
                let mut saved = read_saved_turns();
                if let Some(at) = saved.iter().position(|t| t["id"].as_str() == Some(before)) {
                    saved.truncate(at);
                }
                write_saved_turns(&saved);
                json!({
                    "thread": {
                        "id": THREAD,
                        "historyMode": "legacy",
                        "turns": saved,
                    },
                    "model": "stub-model",
                    "approvalPolicy": request["params"]["approvalPolicy"],
                    "approvalsReviewer": active_reviewer,
                })
            }
            "turn/start" => {
                let mut saved = read_saved_turns();
                turns = (saved.len() as u32) + 1;
                let turn_id = format!("turn-{turns}");
                saved.push(json!({ "id": turn_id }));
                write_saved_turns(&saved);
                json!({ "turn": { "id": turn_id } })
            }
            _ => json!({}),
        };
        emit(&json!({ "id": id, "result": result }));
        let params = &request["params"];
        held = match (method, held.take()) {
            ("turn/start", _) => Turn(turns).start(params, &active_reviewer),
            ("turn/steer", Some((turn, Held::Slow))) => Some((turn, Held::Slow)),
            ("turn/interrupt", Some((turn, Held::Slow))) => {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    turn.interrupted(Held::Slow);
                });
                None
            }
            ("turn/steer", Some((turn, held))) => {
                turn.steered(params, held);
                None
            }
            ("turn/interrupt", Some((turn, held))) => {
                turn.interrupted(held);
                None
            }
            (_, held) => held,
        };
    }
}

fn rewound(
    id: &Value,
    then: &str,
    held: Option<(Turn, Held)>,
    turns: &mut u32,
) -> Option<(Turn, Held)> {
    let mut begin = || {
        *turns += 1;
        let turn = Turn(*turns);
        turn.notify("turn/started", json!({ "turn": { "id": turn.id() } }));
        turn
    };
    let accept = || {
        emit(&json!({ "id": id, "result": {} }));
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    let (turn, says) = match then {
        "a turn starts after" => {
            accept();
            (begin(), "Later words.")
        }
        "a silent turn goes on" => {
            let turn = begin();
            accept();
            (turn, "Removed words.")
        }
        "refused in a silent turn" => {
            let turn = begin();
            emit(&json!({ "id": id, "error": { "code": -32600, "message": "a turn is running" } }));
            for _ in 0..200 {
                turn.notify("item/agentMessage/delta", json!({ "delta": "Removed " }));
            }
            return Some((turn, Held::Text));
        }
        _ => {
            accept();
            (held?.0, "Removed words.")
        }
    };
    turn.notify("item/agentMessage/delta", json!({ "delta": says }));
    turn.reply(says);
    turn.complete("completed");
    None
}

#[derive(Clone, Copy)]
enum Held {
    Command,
    Approval,
    ReviewerAsk,
    AutoHandover,
    Text,
    Slow,
}

#[derive(Clone, Copy)]
struct Turn(u32);

impl Turn {
    fn start(self, params: &Value, reviewer: &str) -> Option<(Self, Held)> {
        self.notify("turn/started", json!({ "turn": { "id": self.id() } }));
        self.read(params);
        let input = params["input"].to_string();
        if input.contains("E2E_AUTO_REVIEW")
            || (input.contains("E2E_REVIEWER_ASK")
                && matches!(reviewer, "auto_review" | "guardian_subagent"))
        {
            self.notify(
                "item/started",
                json!({ "item": self.command("inProgress") }),
            );
            self.auto_review("approved");
            self.item(self.command("completed"));
            self.reply("codex auto-reviewed");
            self.complete("completed");
            return None;
        }
        let held = [
            ("E2E_AUTO_HANDOVER", Held::AutoHandover),
            ("E2E_REVIEWER_ASK", Held::ReviewerAsk),
            ("E2E_SLOW", Held::Slow),
            ("E2E_LONG", Held::Command),
            ("E2E_ASKS", Held::Approval),
            ("E2E_WRITES", Held::Text),
        ]
        .into_iter()
        .find_map(|(mark, held)| input.contains(mark).then_some(held));
        match held {
            None if control("expired").exists() => self.unauthorized(),
            None => {
                self.reply(&format!("codex lead heard turn {}", self.0));
                self.complete("completed");
            }
            Some(Held::Text) => self.notify("item/agentMessage/delta", json!({ "delta": "Wri" })),
            Some(_) => self.notify(
                "item/started",
                json!({ "item": self.command("inProgress") }),
            ),
        }
        if let Some(Held::AutoHandover) = held {
            self.auto_review("aborted");
            std::thread::sleep(std::time::Duration::from_millis(300));
            emit(&json!({
                "id": APPROVAL,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": THREAD,
                    "turnId": self.id(),
                    "itemId": self.command_id(),
                    "command": "sleep 8",
                },
            }));
        }
        if let Some(Held::Approval | Held::ReviewerAsk) = held {
            emit(&json!({
                "id": APPROVAL,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": THREAD,
                    "turnId": self.id(),
                    "itemId": self.command_id(),
                    "command": "sleep 8",
                },
            }));
        }
        held.map(|held| (self, held))
    }

    fn unauthorized(self) {
        if control("refresh-on-unauthorized").exists() {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let _ = fs::write(home().join("auth.json"), r#"{"stand-in":"the Lead's"}"#);
        }
        let error = json!({
            "message": "Your access token could not be refreshed. Please sign in again.",
            "codexErrorInfo": "unauthorized",
        });
        self.notify(
            "turn/completed",
            json!({ "turn": { "id": self.id(), "status": "failed", "error": error } }),
        );
    }

    fn auto_review(self, outcome: &str) {
        let action = json!({
            "type": "command",
            "source": "shell",
            "command": "sleep 8",
            "cwd": ".",
        });
        self.notify(
            "item/autoApprovalReview/started",
            json!({
                "startedAtMs": 1,
                "reviewId": format!("rev-{}", self.0),
                "targetItemId": self.command_id(),
                "review": {
                    "status": "inProgress",
                    "riskLevel": null,
                    "userAuthorization": null,
                    "rationale": null,
                },
                "action": action,
            }),
        );
        self.notify(
            "item/autoApprovalReview/completed",
            json!({
                "startedAtMs": 1,
                "completedAtMs": 2,
                "reviewId": format!("rev-{}", self.0),
                "targetItemId": self.command_id(),
                "decisionSource": "agent",
                "review": {
                    "status": outcome,
                    "riskLevel": "low",
                    "userAuthorization": "high",
                    "rationale": outcome,
                },
                "action": action,
            }),
        );
    }

    fn approved(self) {
        self.notify("serverRequest/resolved", json!({ "requestId": APPROVAL }));
        self.item(self.command("completed"));
        self.reply("codex handed over and approved");
        self.complete("completed");
    }
    fn steered(self, params: &Value, held: Held) {
        self.read(params);
        match held {
            Held::Text => self.reply("Writing"),
            _ => self.item(self.command("completed")),
        }
        self.reply("codex lead heard a steer");
        self.complete("completed");
    }

    fn interrupted(self, held: Held) {
        if matches!(
            held,
            Held::Approval | Held::ReviewerAsk | Held::AutoHandover
        ) {
            self.notify("serverRequest/resolved", json!({ "requestId": APPROVAL }));
            self.item(self.command("declined"));
        }
        self.complete("interrupted");
    }

    fn id(self) -> String {
        format!("turn-{}", self.0)
    }

    fn command_id(self) -> String {
        format!("command-{}", self.0)
    }

    fn command(self, status: &str) -> Value {
        json!({
            "type": "commandExecution",
            "id": self.command_id(),
            "command": "sleep 8",
            "status": status,
        })
    }

    fn read(self, params: &Value) {
        self.item(json!({
            "type": "userMessage",
            "id": format!("user-{}", self.0),
            "clientId": params["clientUserMessageId"],
            "content": params["input"],
        }));
    }

    fn reply(self, text: &str) {
        self.item(json!({
            "type": "agentMessage",
            "id": format!("reply-{}", self.0),
            "text": text,
        }));
    }

    fn complete(self, status: &str) {
        self.notify(
            "thread/tokenUsage/updated",
            json!({ "tokenUsage": {
                "total": { "inputTokens": 40_067, "cachedInputTokens": 17_061, "outputTokens": 632, "reasoningOutputTokens": 22, "totalTokens": 40_699 },
                "last": { "inputTokens": 23_003, "cachedInputTokens": 17_061, "outputTokens": 627, "reasoningOutputTokens": 22, "totalTokens": 23_630 },
                "modelContextWindow": 258_400,
            } }),
        );
        self.notify(
            "turn/completed",
            json!({ "turn": { "id": self.id(), "status": status } }),
        );
    }

    fn item(self, item: Value) {
        self.notify("item/completed", json!({ "item": item }));
    }

    fn notify(self, method: &str, extra: Value) {
        let mut params = json!({ "threadId": THREAD, "turnId": self.id() });
        if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            params.extend(extra.clone());
        }
        emit(&json!({ "method": method, "params": params }));
    }
}

fn record_launch(dir: &Path, args: &[String]) {
    let home = home();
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

fn read_saved_turns() -> Vec<Value> {
    fs::read_to_string(control("saved-turns.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_saved_turns(turns: &[Value]) {
    let _ = fs::create_dir_all(root().join("codex-control"));
    let _ = fs::write(control("saved-turns.json"), json!(turns).to_string());
}

fn emit(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
