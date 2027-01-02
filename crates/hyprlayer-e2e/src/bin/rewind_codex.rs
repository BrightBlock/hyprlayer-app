use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

// WHY: measured on codex 0.174: `thread/rollback` is gone, a legacy thread is listed without a resume,
// and `beforeTurnId` forks it into a new thread that leaves the first as it was.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => println!("codex-cli 0.174.0"),
        Some("app-server") => {
            std::fs::create_dir_all(dir()).expect("the threads dir");
            std::io::stdin()
                .lock()
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str(&line).ok())
                .for_each(|request| serve(&request));
        }
        _ => {}
    }
}

fn dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the stub's own path");
    let root = exe.parent().and_then(Path::parent);
    root.expect("the sandbox root").join("rewind-codex")
}

fn thread_file(id: &str) -> PathBuf {
    dir().join(format!("{id}.json"))
}

fn turns_of(id: &str) -> Option<Vec<Value>> {
    let kept = std::fs::read_to_string(thread_file(id)).ok()?;
    serde_json::from_str(&kept).ok()
}

fn keep(id: &str, turns: &[Value]) {
    std::fs::write(thread_file(id), json!(turns).to_string()).expect("keep the thread");
}

fn resolved_reviewer(params: &Value) -> &'static str {
    match params["approvalsReviewer"].as_str() {
        Some("user") => "user",
        Some("auto_review") => "auto_review",
        Some("guardian_subagent") => "guardian_subagent",
        _ if params["approvalPolicy"] == "on-request" && params["sandbox"] == "workspace-write" => {
            "auto_review"
        }
        _ => "user",
    }
}

fn opened(method: &str, id: &str, turns: &[Value], params: &Value) -> Value {
    let reviewer = resolved_reviewer(params);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir().with_extension("reviewers"))
    {
        let _ = writeln!(file, "{method}:{reviewer}");
    }
    let kind = id.split('-').next();
    json!({
        "thread": { "id": id, "historyMode": kind, "turns": turns },
        "model": "stub-model",
        "approvalsReviewer": reviewer,
    })
}

fn open(method: &str, turns: &[Value], params: &Value) -> Value {
    let threads = std::fs::read_dir(dir()).expect("the threads").flatten();
    let kind = match dir().with_extension("paginated").exists() {
        true => "paginated",
        false => "legacy",
    };
    let id = format!("{kind}-{}", threads.count() + 1);
    keep(&id, turns);
    opened(method, &id, turns, params)
}

fn hold() {
    let held = || dir().with_extension("hold").exists();
    let deadline = Instant::now() + Duration::from_secs(30);
    if held() {
        let _ = std::fs::write(dir().with_extension("holding"), "");
    }
    while held() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn steer() -> MutexGuard<'static, Option<Value>> {
    static STEER: Mutex<Option<Value>> = Mutex::new(None);
    STEER.lock().expect("the steer it has not read")
}

fn notify(method: &str, thread: &str, turn: &Value, key: &str, value: Value) {
    let mut params = json!({ "threadId": thread, "turnId": turn });
    params[key] = value;
    emit(&json!({ "method": method, "params": params }));
}

fn read(thread: &str, turn: &Value, message: &Value) {
    let client = &message["clientUserMessageId"];
    let read = json!({ "type": "userMessage", "id": format!("user-{client}"),
        "clientId": client, "content": message["input"] });
    notify("item/completed", thread, turn, "item", read);
}

fn serve(request: &Value) {
    let (Some(id), Some(method)) = (request.get("id"), request["method"].as_str()) else {
        return;
    };
    let params = &request["params"];
    let thread = params["threadId"].as_str().unwrap_or_default();
    let answer = match (method, turns_of(thread)) {
        ("account/read", _) => json!({ "account": { "type": "chatgpt", "email": "e2e@example.com",
            "planType": "pro" }, "requiresOpenaiAuth": true }),
        ("config/read", _) => json!({ "config": { "approvals_reviewer": null } }),
        ("configRequirements/read", _) => json!({ "requirements": null }),
        ("thread/start", _) => open("thread/start", &[], params),
        ("thread/resume", Some(turns)) => opened("thread/resume", thread, &turns, params),
        ("thread/turns/list", Some(turns)) => {
            json!({ "data": turns.iter().rev().collect::<Vec<_>>(), "nextCursor": null })
        }
        ("thread/fork", Some(turns)) => {
            hold();
            let at = (turns.iter()).position(|turn| turn["id"] == params["beforeTurnId"]);
            open("thread/fork", &turns[..at.unwrap_or(turns.len())], params)
        }
        ("thread/revert", Some(turns)) => {
            let at = (turns.iter()).position(|turn| turn["id"] == params["beforeTurnId"]);
            keep(thread, &turns[..at.expect("a turn it holds")]);
            if let Some(steer) = steer().take() {
                read(thread, &steer["expectedTurnId"], &steer);
            }
            hold();
            json!({})
        }
        ("turn/start", Some(turns)) => return turn(id, thread, turns, params),
        ("turn/steer", Some(_)) => {
            *steer() = Some(params.clone());
            let _ = std::fs::write(dir().with_extension("steered"), "");
            json!({ "turnId": params["expectedTurnId"] })
        }
        ("thread/resume" | "thread/turns/list" | "thread/fork" | "turn/start", None) => {
            return refuse(id, &format!("no rollout found for thread id {thread}"));
        }
        ("thread/rollback", _) => {
            return refuse(id, "Invalid request: unknown variant `thread/rollback`");
        }
        _ => json!({}),
    };
    emit(&json!({ "id": id, "result": answer }));
}

fn turn(request: &Value, thread: &str, mut turns: Vec<Value>, params: &Value) {
    let threads = std::fs::read_dir(dir()).expect("the threads").count();
    let id = format!("turn-{threads}-{}", turns.len() + 1);
    let text = |turn: &Value| turn["said"].as_str().unwrap_or_default().to_string();
    let earlier: Vec<String> = turns.iter().map(text).collect();
    turns.push(json!({ "id": id, "said": params["input"][0]["text"] }));
    keep(thread, &turns);
    emit(&json!({ "id": request, "result": { "turn": { "id": id } } }));
    let turn = json!(id);
    let notify = |method, key, value| notify(method, thread, &turn, key, value);
    notify("turn/started", "turn", json!({ "id": id }));
    read(thread, &turn, params);
    if params["input"][0]["text"].to_string().contains("WORKS_ON") {
        let tool = json!({ "type": "commandExecution", "id": format!("tool-{id}"),
            "command": "sleep 60", "status": "inProgress" });
        return notify("item/started", "item", tool);
    }
    let reply = json!({ "type": "agentMessage", "id": format!("reply-{id}"),
        "text": format!("earlier=[{}]", earlier.join(" | ")) });
    notify("item/completed", "item", reply);
    notify(
        "turn/completed",
        "turn",
        json!({ "id": id, "status": "completed" }),
    );
}

fn refuse(id: &Value, why: &str) {
    emit(&json!({ "id": id, "error": { "code": -32600, "message": why } }));
}

fn emit(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
