//! `opencode serve` for E2E: the OpenCode 2 routes the driver calls, shaped as 2.4.1 answers
//! them, behind HTTP Basic auth with the password from `OPENCODE_SERVER_PASSWORD`. Sessions and
//! credentials live under `$XDG_DATA_HOME`, so they survive a restart and vanish with a data wipe.
//! A run answers each message it reads with `model=<model> earlier=[<this session's earlier
//! prompts>]`. Besides the `opencode` models it serves `<provider>/stub-keyed` for each provider
//! holding a credential, and fails a run on any other model.
//!
//! `$XDG_DATA_HOME/opencode-stub/control.json` shapes each run: `start` and `reply` delay, in ms,
//! the delivery of a message and its reply; `abortDelay` delays a stop's handling. `"ask": true`
//! asks permission for bash before each reply, and `"question": true` a form before that;
//! `"aside": true` follows each ask with a text. `"child": true` asks from a subagent's session,
//! announced with `session.created` naming its parent, and answered only under that session.
//! `"subagent": true` follows each run with a background subagent: its launch, a tool call and a
//! permission ask from its session, then, once `opencode-stub/subagent-release` exists, its result.
//! `"fail": "<message>"` fails each run before any reply. `"lateAsk": true` asks for permission
//! as a stop lands; the stop drops the ask with no reply event, as 2.4.1 does. `"cut": "<event
//! type>"` closes every event stream in place of the next event of that type; the events sent
//! before the driver reconnects are lost, and each new stream starts with `server.connected`.
//! `stubauth` offers an OAuth device sign-in: its attempt completes on the second status read and
//! stores a credential under the label the sign-in asked for. A `DELETE` of the attempt closes it,
//! and a closed attempt reads as not found.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const VERSION: &str = "2.4.1";
const MODELS: [&str; 2] = ["stub-free", "stub-other-free"];
const INTERLEAVED: [&str; 2] = ["Reading the README.", " It says demo."];
const KEYED_MODEL: &str = "stub-keyed";
const STOP_NOTE: &str = "stop note";
const NOTE_ANSWERED: &str = "note answered";
const COMPACTION: &str = "compaction";
const COMMAND: &str = "stub-hello";
const JOB_RESULT: &str = "job result: ";

fn is_queued(item: &Value) -> bool {
    item["delivery"] == "queue"
}

fn is_note(item: &Value) -> bool {
    item["type"] == "synthetic"
        && (item["text"].as_str())
            .is_some_and(|text| text.contains("do not start or go on with the stopped work"))
}

// WHY: on 2.6.7 a background command's result sets off the last request again, stopped or not,
// unless a note read since the last prompt says it was stopped.
fn read_synthetic(
    session: &mut Value,
    id: &str,
    read: &Value,
) -> (Value, (Value, Vec<String>, String)) {
    list(session, "messages").push(json!({ "id": read["id"], "type": "synthetic",
        "text": read["text"], "time": { "created": now() } }));
    let text = read["text"].as_str().unwrap_or_default();
    let asked = if text.starts_with("<background-result") {
        let waiting = list(session, "inbox").len();
        list(session, "inbox").retain(|item| !is_note(item));
        if list(session, "inbox").len() < waiting {
            session["stopped"] = json!(true);
        }
        let outcome = match session["stopped"] == true {
            true => "STUB_OFFERS to go on",
            false => "STUB_GOES_ON",
        };
        format!("{JOB_RESULT}{outcome}")
    } else {
        session["stopped"] = json!(is_note(read));
        // WHY: as 2.6.7, only a run that reads something else as well answers that instead.
        match list(session, "inbox").is_empty() {
            true => NOTE_ANSWERED.to_string(),
            false => STOP_NOTE.to_string(),
        }
    };
    let delivered = json!({ "sessionID": id, "inboxID": read["id"] });
    (delivered, (session["model"].clone(), Vec::new(), asked))
}

struct Request {
    method: String,
    path: String,
    query: String,
    authorized: bool,
    body: Value,
}

/// An ask a run waits on: `Some(true)` allowed or answered, `Some(false)` refused.
struct Ask {
    owner: String,
    answer: Sender<bool>,
    request: Value,
    form: bool,
}

#[derive(Default)]
struct Live {
    running: bool,
    pending: bool,
    stop: Arc<AtomicBool>,
    moved: Arc<AtomicBool>,
}

struct Stub {
    root: PathBuf,
    sandbox_root: PathBuf,
    reverted: AtomicBool,
    subscribers: Mutex<Vec<TcpStream>>,
    unanswered: Mutex<Vec<TcpStream>>,
    publishing: Mutex<()>,
    live: Mutex<HashMap<String, Live>>,
    ended: Condvar,
    asks: Mutex<HashMap<String, Ask>>,
    cut: Mutex<Option<String>>,
    ids: AtomicU64,
    answer_lost: AtomicBool,
    aside: AtomicBool,
    /// Sign-in attempts: their label and how often their status was read.
    attempts: Mutex<HashMap<String, (String, u32)>>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("opencode v{VERSION}");
        return;
    }
    let sandbox_root = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(Path::parent).map(Path::to_path_buf))
        .unwrap_or_default();
    if args.first().map(String::as_str) != Some("serve") {
        let _ = hyprlayer_e2e::launch_capture::begin_launch(
            &sandbox_root,
            "opencode-terminal",
            &args,
            None,
        );
        return;
    }
    let _ =
        hyprlayer_e2e::launch_capture::begin_launch(&sandbox_root, "opencode-server", &args, None);
    if hyprlayer_e2e::launch_capture::has_flag(&sandbox_root, "opencode-exit-early") {
        std::process::exit(1);
    }
    let port: u16 = args
        .windows(2)
        .find(|pair| pair[0] == "--port")
        .and_then(|pair| pair[1].parse().ok())
        .expect("--port");
    let data = std::env::var_os("XDG_DATA_HOME").expect("XDG_DATA_HOME");
    let password = std::env::var("OPENCODE_SERVER_PASSWORD").expect("a server password");
    let root = PathBuf::from(data).join("opencode-stub");
    std::fs::create_dir_all(root.join("sessions")).expect("create the session store");
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind the port");
    #[cfg(unix)]
    exit_with_parent();
    let stub = Arc::new(Stub {
        root,
        sandbox_root,
        reverted: AtomicBool::new(false),
        subscribers: Mutex::new(Vec::new()),
        unanswered: Mutex::new(Vec::new()),
        publishing: Mutex::new(()),
        live: Mutex::new(HashMap::new()),
        ended: Condvar::new(),
        asks: Mutex::new(HashMap::new()),
        cut: Mutex::new(None),
        ids: AtomicU64::new(0),
        answer_lost: AtomicBool::new(false),
        aside: AtomicBool::new(false),
        attempts: Mutex::new(HashMap::new()),
    });
    let auth = format!("Basic {}", base64(&format!("opencode:{password}")));
    for stream in listener.incoming().flatten() {
        let (stub, auth) = (stub.clone(), auth.clone());
        std::thread::spawn(move || {
            if let Some(request) = read_request(&stream, &auth) {
                stub.serve(stream, request);
            }
        });
    }
}

/// The driver runs `opencode serve` in a process group of its own, so no signal to a killed
/// server, or to a test nextest timed out, reaches it; reparented, it exits.
#[cfg(unix)]
fn exit_with_parent() {
    let parent = std::os::unix::process::parent_id();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(200));
            if std::os::unix::process::parent_id() != parent {
                std::process::exit(0);
            }
        }
    });
}

impl Stub {
    fn serve(self: Arc<Self>, mut stream: TcpStream, request: Request) {
        if !request.authorized {
            return respond(stream, 401, &json!({ "_tag": "UnauthorizedError" }));
        }
        let path = request.path.strip_prefix("/api").unwrap_or("");
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        if matches!(
            (request.method.as_str(), segments.as_slice()),
            ("POST", ["session"])
                | ("GET", ["session", _])
                | ("PATCH", ["session", _])
                | ("DELETE", ["session", _])
                | ("POST", ["session", _, "synthetic"])
                | ("POST", ["session", _, "revert", "stage" | "commit"])
                | ("DELETE", ["session", _, "revert"])
                | ("POST", ["session", _, "prompt"])
        ) {
            hyprlayer_e2e::launch_capture::record_http_request(
                &self.sandbox_root,
                &request.method,
                path,
                &request.body,
            );
        }
        match (request.method.as_str(), segments.as_slice()) {
            ("GET", ["info"]) => respond(
                stream,
                200,
                &json!({ "version": VERSION, "pid": std::process::id(), "urls": [], "paths": { "tmp": "/tmp" } }),
            ),
            ("GET", ["session", ..]) if self.control().deaf => {
                respond(stream, 503, &json!({ "_tag": "ServiceUnavailableError" }))
            }
            ("GET", ["event"]) if self.control().events == "never" => {
                self.unanswered.lock().unwrap().push(stream);
            }
            ("GET", ["event"]) if self.control().events == "exit" => {
                eprintln!("the stub gives up");
                std::process::exit(3);
            }
            ("GET", ["event"]) => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let connected = "data: {\"type\":\"server.connected\",\"data\":{}}\n\n";
                if stream.write_all(head.as_bytes()).is_ok()
                    && stream.write_all(connected.as_bytes()).is_ok()
                {
                    self.subscribers.lock().unwrap().push(stream);
                }
            }
            ("GET", ["model"]) => {
                let model = |provider: &str, id: &str| json!({ "id": id, "providerID": provider, "name": id, "limit": { "context": 200000, "output": 8192 } });
                let mut models: Vec<Value> =
                    MODELS.iter().map(|id| model("opencode", id)).collect();
                for provider in self.keyed() {
                    models.push(model(&provider, KEYED_MODEL));
                }
                respond(stream, 200, &json!({ "data": models }))
            }
            ("GET", ["command"]) => respond(stream, 200, &json!({ "data": [{ "name": COMMAND }] })),
            ("GET", ["skill"]) => respond(stream, 200, &json!({ "data": [] })),
            ("GET", ["integration"]) => {
                respond(stream, 200, &json!({ "data": [stub_integration()] }))
            }
            ("GET", ["integration", "stubauth"]) => {
                respond(stream, 200, &json!({ "data": stub_integration() }))
            }
            ("POST", ["integration", "stubauth", "connect", "oauth"]) => {
                let id = format!("con_{}", self.next());
                let label = request.body["label"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.attempts.lock().unwrap().insert(id.clone(), (label, 0));
                respond(
                    stream,
                    200,
                    &json!({ "data": {
                    "attemptID": id, "url": "https://example.invalid/device", "instructions": "Enter code: STUB-CODE",
                    "mode": "auto", "time": { "created": now(), "expires": now() + 600_000 },
                } }),
                )
            }
            ("GET", ["integration", "stubauth", "connect", "oauth", attempt]) => {
                let done = {
                    let mut attempts = self.attempts.lock().unwrap();
                    attempts.get_mut(*attempt).map(|(label, reads)| {
                        *reads += 1;
                        (*reads >= 2).then(|| label.clone())
                    })
                };
                match done {
                    None => respond(stream, 404, &json!({ "_tag": "NotFoundError" })),
                    Some(None) => respond(stream, 200, &json!({ "data": { "status": "pending" } })),
                    Some(Some(label)) => {
                        if self.attempts.lock().unwrap().remove(*attempt).is_some() {
                            let entry = json!({ "id": format!("crd_{}", self.next()), "integrationID": "stubauth",
                                "label": label, "active": true,
                                "value": { "type": "oauth", "methodID": "device", "refresh": "r", "access": "a", "expires": 1 } });
                            self.edit_credentials(|all| all.push(entry));
                        }
                        respond(stream, 200, &json!({ "data": { "status": "complete" } }))
                    }
                }
            }
            ("DELETE", ["integration", "stubauth", "connect", "oauth", attempt]) => {
                if self.attempts.lock().unwrap().remove(*attempt).is_some() {
                    respond_empty(stream)
                } else {
                    respond(stream, 404, &json!({ "_tag": "NotFoundError" }))
                }
            }
            ("GET", ["credential"]) => respond(stream, 200, &json!({ "data": self.credentials() })),
            ("POST", ["credential"]) => {
                let id = format!("crd_{}", self.next());
                let entry = json!({
                    "id": id, "integrationID": request.body["integrationID"],
                    "label": request.body["label"], "active": true, "value": request.body["value"],
                });
                self.edit_credentials(|all| all.push(entry.clone()));
                respond(stream, 200, &json!({ "data": entry }))
            }
            ("DELETE", ["credential", id]) => {
                self.edit_credentials(|all| all.retain(|c| c["id"] != *id));
                respond_empty(stream)
            }
            ("POST", ["session"]) => {
                let id = format!("ses_stub{}", self.next());
                let model = request.body.pointer("/model/id").and_then(Value::as_str);
                let provider = request
                    .body
                    .pointer("/model/providerID")
                    .and_then(Value::as_str);
                let session = json!({
                    "model": model.map(|m| json!({ "id": m, "providerID": provider })),
                    "directory": request.body.pointer("/location/directory"),
                    "createBody": request.body,
                    "agentPrompts": [],
                    "prompts": [], "messages": [], "inbox": [], "seq": 0,
                });
                replace(&self.file(&id), &session);
                respond(stream, 200, &json!({ "data": { "id": id } }))
            }
            ("GET", ["session", "active"]) => {
                self.wait_until(!self.control().active_waits_for_end, || {
                    !self.live.lock().unwrap().values().any(|l| l.running)
                });
                let live = self.live.lock().unwrap();
                let active: serde_json::Map<String, Value> = live
                    .iter()
                    .filter(|(_, l)| l.running)
                    .map(|(id, _)| (id.clone(), json!({ "type": "running" })))
                    .collect();
                respond(stream, 200, &json!({ "data": active }))
            }
            ("GET", ["session", id]) => match self.load(id) {
                Some(_) => respond(stream, 200, &json!({ "data": { "id": id } })),
                None => not_found(stream, id),
            },
            ("DELETE", ["session", id]) => {
                let _lock = self.lock();
                let _ = std::fs::remove_file(self.file(id));
                respond_empty(stream)
            }
            ("POST", ["session", id, "model"]) => {
                let model = request.body["model"].clone();
                match self.edit(id, |session| session["model"] = model) {
                    Some(()) => respond_empty(stream),
                    None => not_found(stream, id),
                }
            }
            ("GET", ["session", id, "message"]) => {
                if self.reverted.swap(false, Ordering::SeqCst)
                    && hyprlayer_e2e::launch_capture::has_flag(
                        &self.sandbox_root,
                        "opencode-hold-after-revert",
                    )
                {
                    let held = self
                        .sandbox_root
                        .join("launch-record")
                        .join("opencode-held-after-revert");
                    let _ = std::fs::write(&held, "1\n");
                    let deadline = Instant::now() + Duration::from_secs(30);
                    while hyprlayer_e2e::launch_capture::has_flag(
                        &self.sandbox_root,
                        "opencode-hold-after-revert",
                    ) && Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                let Some(session) = self.load(id) else {
                    return not_found(stream, id);
                };
                let mut messages = session["messages"].as_array().cloned().unwrap_or_default();
                if param(&request.query, "order") == Some("desc") {
                    messages.reverse();
                }
                let number = |key| param(&request.query, key).and_then(|n| n.parse().ok());
                let from = number("cursor").unwrap_or(0).min(messages.len());
                let mut page = messages.split_off(from);
                let limit = number("limit").unwrap_or(page.len());
                let next = (page.len() > limit).then(|| (from + limit).to_string());
                page.truncate(limit);
                respond(
                    stream,
                    200,
                    &json!({ "data": page, "cursor": { "next": next } }),
                )
            }
            ("POST", ["session", id, "revert", "stage"]) => {
                let first = request.body["messageID"].clone();
                let staged = self.edit(id, |session| {
                    let known = list(session, "messages").iter().any(|m| m["id"] == first);
                    if known {
                        session["revert"] = first;
                    }
                    known
                });
                match staged {
                    Some(true) => respond(stream, 200, &json!({ "data": {} })),
                    _ => not_found(stream, id),
                }
            }
            ("POST", ["session", id, "revert", "commit"]) => {
                self.reverted.store(true, Ordering::SeqCst);
                self.edit(id, |session| {
                    let first = session["revert"].take();
                    let messages = list(session, "messages");
                    let kept = messages.iter().position(|m| m["id"] == first);
                    messages.truncate(kept.unwrap_or(messages.len()));
                    let said = messages.iter().filter(|m| m["type"] == "user").count();
                    list(session, "prompts").truncate(said);
                });
                respond_empty(stream)
            }
            ("DELETE", ["session", id, "revert"]) => {
                self.edit(id, |session| session["revert"] = Value::Null);
                respond_empty(stream)
            }
            ("POST", ["session", id, "prompt"]) => {
                if self.load(id).is_none() {
                    return not_found(stream, id);
                }
                let message = request.body["id"].as_str().unwrap_or_default().to_string();
                let text = request.body["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if text.contains("E2E_CONFLICT") {
                    return conflict(stream, "ConflictError", &message);
                }
                let entry = json!({ "id": message, "sessionID": id, "type": "user",
                    "payload": { "text": text }, "delivery": "steer" });
                self.enqueue(id, &message, &text);
                respond(stream, 200, &json!({ "data": entry }));
            }
            ("POST", ["session", id, "command"]) => {
                let control = self.control();
                if control.cut_command {
                    *self.cut.lock().unwrap() = Some("session.inbox.enqueued".into());
                }
                let text = format!("{COMMAND} {}", request.body["text"].as_str().unwrap_or(""));
                self.enqueue(id, &format!("msg_stub{}", self.next()), &text);
                std::thread::sleep(control.command_answer);
                respond_empty(stream);
            }
            ("GET", ["experimental", "session", id, "log"]) => {
                let Some(session) = self.load(id) else {
                    return not_found(stream, id);
                };
                let synced =
                    json!({ "type": "log.synced", "aggregateID": id, "seq": session["seq"] });
                let body = format!("data: {synced}\n\n");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
            ("GET", ["experimental", "job"]) => {
                let job = json!({ "id": "sh_job", "kind": "shell", "status": "running" });
                let control = self.control();
                let listed =
                    !control.subagents_job || param(&request.query, "descendants") == Some("true");
                let jobs = Vec::from_iter((control.job && listed).then_some(job));
                respond(stream, 200, &json!({ "data": jobs }))
            }
            ("POST", ["session", id, "synthetic"]) if request.body["resume"] == false => {
                let note = request.body["id"].as_str().map(str::to_string);
                let item_id = note.unwrap_or_else(|| format!("msg_stub{}", self.next()));
                let text = request.body["text"].as_str().unwrap_or_default();
                if request.body["description"].as_str() == Some("agent") {
                    let _ = self.edit(id, |session| {
                        list(session, "messages").push(json!({
                            "id": item_id,
                            "type": "synthetic",
                            "description": "agent",
                            "text": text,
                            "time": { "created": now() },
                        }));
                        list(session, "agentPrompts").push(json!(text));
                    });
                } else {
                    self.park(id, item_id, text);
                }
                respond(stream, 200, &json!({ "data": {} }))
            }
            ("POST", ["session", id, "compact"]) => {
                let item = request.body["id"].as_str().unwrap_or_default().to_string();
                self.publish(id, "session.inbox.enqueued", |session, _| {
                    list(session, "inbox").push(json!({ "id": item, "type": COMPACTION }));
                    json!({ "sessionID": id, "inboxID": item,
                        "item": { "type": COMPACTION, "payload": {}, "delivery": "steer" } })
                });
                self.wake(id);
                respond(stream, 200, &json!({ "data": { "id": item } }));
            }
            ("GET", ["session", id, "inbox"]) => {
                let inbox = || self.load(id).map_or(json!([]), |s| s["inbox"].clone());
                self.wait_until(!self.control().inbox_waits_for_delivery, || {
                    inbox() == json!([])
                });
                respond(stream, 200, &json!({ "data": inbox() }))
            }
            ("DELETE", ["session", id, "inbox", message]) => {
                let control = self.control();
                std::thread::sleep(control.slow_cancels);
                if control.refuses_cancels {
                    let busy = json!({ "message": "busy" });
                    return respond(stream, 503, &busy);
                }
                let order = self.publishing.lock().unwrap();
                let cancelled = self.commit(id, |session, _| {
                    let inbox = list(session, "inbox");
                    let at = inbox.iter().position(|m| m["id"] == *message)?;
                    inbox.remove(at);
                    Some((json!({ "sessionID": id, "inboxID": message }), ()))
                });
                respond_empty(stream);
                if let Some((record, ())) = cancelled {
                    std::thread::sleep(self.control().late_cancels);
                    self.send("session.inbox.cancelled", record);
                }
                drop(order);
            }
            // WHY: as 2.4.2 and 2.6.7, only a change is taken, and only one to `steer` starts a run.
            ("PATCH", ["session", id, "inbox", message]) => {
                let to = request.body["delivery"].as_str().unwrap_or_default();
                let changed =
                    self.publish_if(id, "session.inbox.delivery.changed", |session, _| {
                        let item = (list(session, "inbox").iter_mut()).find(|item| {
                            item["id"] == *message && is_queued(item) != (to == "queue")
                        })?;
                        item["delivery"] = json!(to);
                        Some((
                            json!({ "sessionID": id, "inboxID": message, "delivery": to }),
                            (),
                        ))
                    });
                if changed.is_none() {
                    return conflict(stream, "ConflictError", message);
                }
                if to == "steer" {
                    self.wake(id);
                }
                respond_empty(stream);
            }
            ("PATCH", ["session", id]) => {
                if self.control().refuses_permission_patch {
                    return respond(
                        stream,
                        500,
                        &json!({ "message": "permission patch refused" }),
                    );
                }
                if let Some(perms) = request.body.get("permissions").cloned() {
                    let _ = self.commit(id, |session, _| {
                        session["permissions"] = perms.clone();
                        if !session["patchedPermissions"].is_array() {
                            session["patchedPermissions"] = json!([]);
                        }
                        list(session, "patchedPermissions").push(perms);
                        Some((Value::Null, ()))
                    });
                }
                respond_empty(stream);
            }
            ("POST", ["session", id, "background"]) => {
                if let Some(session) = self.live.lock().unwrap().get(*id) {
                    session.moved.store(true, Ordering::SeqCst);
                }
                respond_empty(stream);
            }
            ("POST", ["session", id, "interrupt"]) => self.interrupt(stream, id),
            ("GET", ["session", id, kind @ ("permission" | "form")]) => {
                if self.load(id).is_none() {
                    return not_found(stream, id);
                }
                let form = *kind == "form";
                let asks = self.asks.lock().unwrap();
                let open: Vec<&Value> = asks
                    .values()
                    .filter(|ask| ask.form == form && ask.owner == *id)
                    .map(|ask| &ask.request)
                    .collect();
                respond(stream, 200, &json!({ "data": open }))
            }
            ("POST", ["session", owner, "permission", ask, "reply"]) => {
                let allowed = request.body["decision"] != "reject";
                self.answer(
                    stream,
                    owner,
                    ask,
                    allowed,
                    "permission.replied",
                    json!({
                        "sessionID": owner, "requestID": ask, "reply": request.body["decision"],
                    }),
                );
            }
            ("POST", ["session", owner, "form", ask, "reply"]) => {
                self.answer(
                    stream,
                    owner,
                    ask,
                    true,
                    "form.replied",
                    json!({
                        "sessionID": owner, "id": ask, "answer": request.body["answer"],
                    }),
                );
            }
            ("DELETE", ["session", owner, "form", ask]) => {
                self.answer(
                    stream,
                    owner,
                    ask,
                    false,
                    "form.cancelled",
                    json!({ "sessionID": owner, "id": ask }),
                );
            }
            _ => respond(stream, 404, &json!({ "_tag": "NotFoundError" })),
        }
    }

    fn enqueue(self: &Arc<Self>, id: &str, item: &str, text: &str) {
        self.publish(id, "session.inbox.enqueued", |session, _| {
            list(session, "inbox").push(json!({ "id": item, "type": "user", "text": text }));
            json!({ "sessionID": id, "inboxID": item,
                "item": { "type": "user", "payload": { "text": text }, "delivery": "steer" } })
        });
        self.wake(id);
    }

    fn wait_until(&self, at_once: bool, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while !at_once && !ready() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // WHY: as 2.4.1, a wake during a run is remembered: the run drains the inbox again, or another follows it.
    fn wake(self: &Arc<Self>, id: &str) {
        let start = {
            let mut live = self.live.lock().unwrap();
            let session = live.entry(id.to_string()).or_default();
            session.pending = session.running;
            !session.running && self.waiting(id) && !std::mem::replace(&mut session.running, true)
        };
        if start {
            self.start(id);
        }
    }

    fn waiting(&self, id: &str) -> bool {
        self.load(id).is_some_and(|s| s["inbox"] != json!([]))
    }

    fn start(self: &Arc<Self>, id: &str) {
        let (stop, moved) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        {
            let mut live = self.live.lock().unwrap();
            let session = live.get_mut(id).unwrap();
            (session.stop, session.moved) = (stop.clone(), moved.clone());
        }
        if self.aside.swap(false, Ordering::SeqCst) {
            self.tell_result(
                id,
                "<background-result kind=\"shell\" id=\"sh_stub\" state=\"completed\">\nslept\n</background-result>",
            );
        }
        self.tell(id, "session.execution.started", json!({ "sessionID": id }));
        let (stub, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            let control = stub.control();
            let ended = AtomicBool::new(false);
            std::thread::scope(|scope| {
                if control.busy {
                    scope.spawn(|| stub.chatter(&id, &ended));
                }
                stub.run(&id, &stop, &moved, &control);
                ended.store(true, Ordering::SeqCst);
            });
            if control.idle_cut {
                stub.drop_streams();
            }
            if control.subagent {
                stub.subagent(&id, &control, &stop);
            }
        });
    }

    fn chatter(&self, id: &str, ended: &AtomicBool) {
        while !ended.load(Ordering::SeqCst) {
            self.tell(id, "session.step.first-token", json!({ "sessionID": id }));
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Reads the inbox until it is empty, answering each message, then ends.
    fn run(self: &Arc<Self>, id: &str, stop: &AtomicBool, moved: &AtomicBool, control: &Control) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !control.cut_command
            && self.subscribers.lock().unwrap().is_empty()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.cut.lock().unwrap().clone_from(&control.cut);
        loop {
            if !pause(control.start, stop) {
                return self.stopped(id, stop, None);
            }
            if control.fails_unread {
                self.live.lock().unwrap().get_mut(id).unwrap().pending = false;
                let error = json!({ "type": "provider.unknown", "message": "no answer" });
                return self.end(id, "failed", json!({ "sessionID": id, "error": error }));
            }
            let Some((model, prompts, asked)) =
                self.publish_if(id, "session.inbox.delivered", |session, _| {
                    let inbox = list(session, "inbox");
                    // WHY: as 2.6.7, a compaction runs ahead of whatever waits before it.
                    let next = (inbox.iter().position(|item| item["type"] == COMPACTION))
                        .or_else(|| inbox.iter().position(|item| !is_queued(item)));
                    let read =
                        (!inbox.is_empty()).then(|| inbox.remove(next.unwrap_or_default()))?;
                    if read["type"] == "synthetic" {
                        return Some(read_synthetic(session, id, &read));
                    }
                    if read["type"] == COMPACTION {
                        session["stopped"] = json!(false);
                        list(session, "messages").push(json!({ "id": read["id"],
                            "type": COMPACTION, "reason": "manual",
                            "time": { "created": now() } }));
                        let delivered = json!({ "sessionID": id, "inboxID": read["id"] });
                        return Some((delivered, (Value::Null, Vec::new(), COMPACTION.into())));
                    }
                    let notice = (read["text"].as_str())
                        .is_some_and(|text| text.starts_with("[from hyprlayer"));
                    if !notice {
                        session["stopped"] = json!(false);
                    }
                    let prompts: Vec<String> =
                        serde_json::from_value(session["prompts"].clone()).unwrap_or_default();
                    list(session, "prompts").push(read["text"].clone());
                    list(session, "messages").push(json!({ "id": read["id"], "type": "user",
                        "text": read["text"], "time": { "created": now() } }));
                    let delivered = json!({ "sessionID": id, "inboxID": read["id"] });
                    let asked = read["text"].as_str().unwrap_or_default().to_string();
                    Some((delivered, (session["model"].clone(), prompts, asked)))
                })
            else {
                let mut live = self.live.lock().unwrap();
                if live
                    .get_mut(id)
                    .is_some_and(|l| std::mem::take(&mut l.pending))
                {
                    continue;
                }
                break;
            };
            if asked == STOP_NOTE {
                continue;
            }
            if asked == COMPACTION {
                self.tell(id, "session.compaction.started", json!({ "sessionID": id }));
                if !pause(control.compact, stop) {
                    return self.stopped(id, stop, None);
                }
                self.tell(id, "session.compaction.ended", json!({ "sessionID": id }));
                continue;
            }
            let control = &control.told_by(&asked);
            let reply = match asked.strip_prefix(JOB_RESULT) {
                Some(outcome) => outcome.to_string(),
                None if asked == NOTE_ANSWERED => "STUB_ANSWERS_THE_NOTE".to_string(),
                None => format!(
                    "model={} earlier=[{}]",
                    model["id"].as_str().unwrap_or("default"),
                    prompts.join(" | ")
                ),
            };
            let assistant = format!("msg_stub{}", self.next());
            self.publish(id, "session.step.started", |session, _| {
                list(session, "messages").push(
                    json!({ "id": assistant, "type": "assistant", "agent": control.agent,
                    "content": [], "time": { "created": now() } }),
                );
                json!({ "sessionID": id, "assistantMessageID": assistant, "agent": control.agent,
                    "model": model, "started": now() })
            });
            let failure = control.fail.clone().or_else(|| self.unknown_model(&model));
            if let Some(failure) = failure {
                let error = json!({ "type": "provider.unknown", "message": failure });
                self.step_failed(id, &assistant, &error);
                return self.end(id, "failed", json!({ "sessionID": id, "error": error }));
            }
            if let Some(eval_reply) = self.eval_prompt_tool(id, &asked, &assistant, control, stop) {
                match eval_reply {
                    EvalOutcome::Reply(text) => {
                        if !pause(control.reply, stop)
                            || !self.say(id, &assistant, &text, control, stop)
                        {
                            return self.stopped(id, stop, Some(&assistant));
                        }
                        self.step_ended(id, &assistant, "stop");
                        continue;
                    }
                    EvalOutcome::Refused => {
                        self.step_failed(id, &assistant, &aborted());
                        let reason = if control.parks { "user" } else { "shutdown" };
                        if control.parks {
                            self.live.lock().unwrap().get_mut(id).unwrap().pending = false;
                        }
                        return self.end(
                            id,
                            "interrupted",
                            json!({ "sessionID": id, "reason": reason }),
                        );
                    }
                    EvalOutcome::Stopped => return self.stopped(id, stop, Some(&assistant)),
                }
            }
            if control.interleaved || control.call_mid_text {
                if !self.call_mid_text(id, &assistant, control, stop)
                    || (control.interleaved && !self.reply_mid_thought(id, control, stop))
                {
                    return self.stopped(id, stop, Some(&assistant));
                }
                continue;
            }
            if control.thinks {
                if !self.think_then_write(id, &assistant, control, stop) {
                    return self.stopped(id, stop, Some(&assistant));
                }
                continue;
            }
            if control.shell {
                if !self.shell(id, &assistant, stop, moved) {
                    return self.stopped(id, stop, Some(&assistant));
                }
                continue;
            }
            for (on, form) in [(control.question, true), (control.ask, false)] {
                match on.then(|| self.asked(id, &assistant, form, control, stop, None)) {
                    Some(Asked::Stopped) => return self.stopped(id, stop, Some(&assistant)),
                    Some(Asked::Refused) => {
                        self.step_failed(id, &assistant, &aborted());
                        // WHY: 2.6.7 leaves what waited out a refused ask unread; 2.4 reads it in another run.
                        let reason = if control.parks { "user" } else { "shutdown" };
                        if control.parks {
                            self.live.lock().unwrap().get_mut(id).unwrap().pending = false;
                        }
                        return self.end(
                            id,
                            "interrupted",
                            json!({ "sessionID": id, "reason": reason }),
                        );
                    }
                    _ => {}
                }
            }
            if !pause(control.reply, stop) || !self.say(id, &assistant, &reply, control, stop) {
                return self.stopped(id, stop, Some(&assistant));
            }
            self.step_ended(id, &assistant, "stop");
        }
        self.end(id, "succeeded", json!({ "sessionID": id }));
    }

    fn say(
        &self,
        id: &str,
        assistant: &str,
        text: &str,
        control: &Control,
        stop: &AtomicBool,
    ) -> bool {
        let ordinal = self.publish_if(id, "session.text.started", |session, _| {
            let content = list(stored(session, assistant), "content");
            let ordinal = content.iter().filter(|c| c["type"] == "text").count();
            content.push(json!({ "type": "text", "text": "" }));
            Some((
                json!({ "sessionID": id, "assistantMessageID": assistant, "ordinal": ordinal }),
                ordinal,
            ))
        });
        let write = |session: &mut Value, text: &str| {
            if let Some(last) = list(stored(session, assistant), "content").last_mut() {
                last["text"] = json!(text);
            }
        };
        let delta = |delta: &str| {
            self.emit(
                "session.text.delta",
                json!({ "sessionID": id, "assistantMessageID": assistant,
                    "ordinal": ordinal, "delta": delta }),
            );
        };
        let (first, rest) = text.split_at("model=".len());
        delta(first);
        // WHY: 2.6 stores a text while it streams; 2.4 stores it empty until it ends.
        if control.partial {
            self.edit(id, |session| write(session, first));
        }
        if !pause(control.mid_text, stop) {
            return false;
        }
        delta(rest);
        self.publish(id, "session.text.ended", |session, _| {
            write(session, text);
            json!({ "sessionID": id, "assistantMessageID": assistant, "ordinal": ordinal, "text": text })
        });
        true
    }

    fn step_failed(&self, id: &str, assistant: &str, error: &Value) {
        self.publish(id, "session.step.failed", |session, _| {
            let step = stored(session, assistant);
            step["error"] = error.clone();
            step["finish"] = json!("error");
            step["time"]["completed"] = json!(now());
            json!({ "sessionID": id, "assistantMessageID": assistant, "error": error })
        });
    }

    // WHY: 2.6.7 opens a thinking model's text before it closes the reasoning, and reports a call before it
    // closes the text; a text may go on while the call's input is written.
    fn call_mid_text(&self, id: &str, step: &str, control: &Control, stop: &AtomicBool) -> bool {
        let call = format!("call_stub{}", self.next());
        let tool =
            |state: Value| json!({ "type": "tool", "id": call, "name": "shell", "state": state });
        let input = json!({ "command": "cat README.md" });
        let result = json!([{ "type": "text", "text": "# demo" }]);
        self.think_aloud(id, step);
        self.part(
            id,
            step,
            "tool.input.started",
            (2, tool(json!({ "status": "streaming", "input": "" }))),
            json!({ "id": call, "name": "shell" }),
        );
        let goes_on = !control.mid_text.is_zero();
        if goes_on {
            if !pause(control.mid_text, stop) {
                return false;
            }
            self.write_on(id, step);
        }
        self.thought(id, step, "STUB_THOUGHT_1");
        self.part(
            id,
            step,
            "tool.called",
            (2, tool(json!({ "status": "running", "input": input }))),
            json!({ "id": call, "input": input }),
        );
        if control.unclosed {
            return false;
        }
        self.written(
            id,
            step,
            &INTERLEAVED[..if goes_on { 2 } else { 1 }].concat(),
        );
        self.part(
            id,
            step,
            "tool.success",
            (
                2,
                tool(json!({ "status": "completed", "input": input, "content": result })),
            ),
            json!({ "id": call, "content": result }),
        );
        self.step_ended(id, step, "tool-calls");
        true
    }

    fn shell(&self, id: &str, step: &str, stop: &AtomicBool, moved: &AtomicBool) -> bool {
        let call = format!("call_stub{}", self.next());
        let input = json!({ "command": "sleep 60" });
        let tool =
            |state: Value| json!({ "type": "tool", "id": call, "name": "shell", "state": state });
        self.part(
            id,
            step,
            "tool.input.started",
            (0, tool(json!({ "status": "streaming", "input": "" }))),
            json!({ "id": call, "name": "shell" }),
        );
        self.part(
            id,
            step,
            "tool.called",
            (0, tool(json!({ "status": "running", "input": input }))),
            json!({ "id": call, "input": input }),
        );
        self.part(
            id,
            step,
            "tool.progress",
            (0, tool(json!({ "status": "running", "input": input }))),
            json!({ "id": call, "metadata": { "shellID": "sh_stub" } }),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !moved.load(Ordering::SeqCst) {
            let stopped = !pause(Duration::from_millis(10), stop);
            if (stopped && !moved.load(Ordering::SeqCst)) || Instant::now() > deadline {
                self.tell(
                    id,
                    "session.tool.failed",
                    json!({ "sessionID": id, "assistantMessageID": step, "id": call, "error": aborted() }),
                );
                return false;
            }
        }
        let result = json!([{ "type": "text", "text": "Command moved to the background (shell ID: sh_stub)" }]);
        self.aside.store(true, Ordering::SeqCst);
        self.part(
            id,
            step,
            "tool.success",
            (
                0,
                tool(json!({ "status": "completed", "input": input, "content": result })),
            ),
            json!({ "id": call, "content": result }),
        );
        self.step_ended(id, step, "tool-calls");
        true
    }

    fn reply_mid_thought(&self, id: &str, control: &Control, stop: &AtomicBool) -> bool {
        let step = format!("msg_stub{}", self.next());
        self.publish(id, "session.step.started", |session, _| {
            list(session, "messages")
                .push(json!({ "id": step, "type": "assistant", "agent": "build",
                "content": [], "time": { "created": now() } }));
            json!({ "sessionID": id, "assistantMessageID": step, "agent": "build" })
        });
        self.think_aloud(id, &step);
        let release = self.root.join("reply-release");
        while !release.exists() {
            if !pause(Duration::from_millis(50), stop) {
                return false;
            }
        }
        self.thought(id, &step, "STUB_THOUGHT_2");
        if !matches!(
            self.asked(id, &step, false, control, stop, None),
            Asked::Allowed
        ) {
            return false;
        }
        self.write_on(id, &step);
        self.written(id, &step, &INTERLEAVED.concat());
        self.step_ended(id, &step, "stop");
        true
    }

    fn think_then_write(&self, id: &str, step: &str, control: &Control, stop: &AtomicBool) -> bool {
        self.think_aloud(id, step);
        if !pause(control.mid_text, stop) {
            self.written(id, step, INTERLEAVED[0]);
            self.thought(id, step, "STUB_THOUGHT");
            return false;
        }
        self.thought(id, step, "STUB_THOUGHT");
        self.write_on(id, step);
        self.written(id, step, &INTERLEAVED.concat());
        self.step_ended(id, step, "stop");
        true
    }

    fn think_aloud(&self, id: &str, step: &str) {
        let first = json!({ "ordinal": 0 });
        let empty = |kind: &str| json!({ "type": kind, "text": "" });
        self.part(
            id,
            step,
            "reasoning.started",
            (0, empty("reasoning")),
            first.clone(),
        );
        self.part(id, step, "text.started", (1, empty("text")), first);
        self.write(id, step, INTERLEAVED[0], INTERLEAVED[0]);
    }

    fn write_on(&self, id: &str, step: &str) {
        self.write(id, step, INTERLEAVED[1], &INTERLEAVED.concat());
    }

    fn write(&self, id: &str, step: &str, delta: &str, so_far: &str) {
        self.edit(id, |session| {
            list(stored(session, step), "content")[1]["text"] = json!(so_far);
        });
        self.emit(
            "session.text.delta",
            json!({ "sessionID": id, "assistantMessageID": step, "ordinal": 0, "delta": delta }),
        );
    }

    fn thought(&self, id: &str, step: &str, text: &str) {
        let stored = json!({ "type": "reasoning", "text": text });
        let data = json!({ "ordinal": 0, "text": text });
        self.part(id, step, "reasoning.ended", (0, stored), data);
    }

    fn written(&self, id: &str, step: &str, text: &str) {
        let stored = json!({ "type": "text", "text": text });
        let data = json!({ "ordinal": 0, "text": text });
        self.part(id, step, "text.ended", (1, stored), data);
    }

    fn part(&self, id: &str, step: &str, kind: &str, (at, item): (usize, Value), more: Value) {
        self.publish(id, &format!("session.{kind}"), |session, _| {
            let content = list(stored(session, step), "content");
            match content.get_mut(at) {
                Some(slot) => *slot = item,
                None => content.push(item),
            }
            let mut data = more;
            data["sessionID"] = json!(id);
            data["assistantMessageID"] = json!(step);
            data
        });
    }

    fn step_ended(&self, id: &str, step: &str, finish: &str) {
        self.publish(id, "session.step.ended", |session, _| {
            stored(session, step)["time"]["completed"] = json!(now());
            json!({ "sessionID": id, "assistantMessageID": step, "finish": finish, "cost": 0.0,
                "tokens": { "input": 10, "output": 5, "reasoning": 0, "cache": { "read": 0, "write": 0 } } })
        });
    }

    fn subagent(&self, id: &str, control: &Control, stop: &AtomicBool) {
        let assistant = format!("msg_stub{}", self.next());
        let launch = "call_sub";
        let child = format!("ses_stubchild{}", self.next());
        let called = |session: &str, call: &str, name: &str, input: Value| {
            self.tell(
                session,
                "session.tool.input.started",
                json!({ "sessionID": session, "assistantMessageID": assistant, "id": call, "name": name }),
            );
            self.tell(
                session,
                "session.tool.called",
                json!({ "sessionID": session, "assistantMessageID": assistant, "id": call, "input": input }),
            );
        };
        called(
            id,
            launch,
            "subagent",
            json!({ "agent": "general", "description": "Read the config", "prompt": "read it" }),
        );
        self.born(&child, id);
        self.tell(
            id,
            "session.tool.success",
            json!({ "sessionID": id, "assistantMessageID": assistant, "id": launch,
            "content": [{ "type": "text", "text": "working" }],
            "metadata": { "sessionID": child, "status": "running" } }),
        );
        let call = "call_child";
        called(
            &child,
            call,
            "shell",
            json!({ "command": "cat config.toml" }),
        );
        let source = Some((child.as_str(), call));
        if !matches!(
            self.asked(id, &assistant, false, control, stop, source),
            Asked::Allowed
        ) {
            return;
        }
        let release = self.root.join("subagent-release");
        let deadline = Instant::now() + Duration::from_secs(120);
        while !release.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.tell_result(
            id,
            &format!(
                "<background-result kind=\"subagent\" sessionID=\"{child}\" state=\"completed\" description=\"Read the config\">\nSTUB_CHILD_RESULT\n</background-result>"
            ),
        );
    }

    fn park(&self, id: &str, item: String, text: &str) {
        self.publish(id, "session.inbox.enqueued", |session, _| {
            list(session, "inbox").push(json!({ "id": item, "type": "synthetic", "text": text }));
            json!({ "sessionID": id, "inboxID": item,
                "item": { "type": "synthetic", "payload": { "text": text }, "delivery": "steer" } })
        });
    }

    fn job_ends(self: &Arc<Self>, id: &str) {
        let (stub, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            let release = stub.root.join("job-release");
            let deadline = Instant::now() + Duration::from_secs(60);
            while !release.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            stub.park(
                &id,
                format!("msg_stub{}", stub.next()),
                "<background-result kind=\"shell\" id=\"sh_job\" state=\"completed\">\nslept\n</background-result>",
            );
            stub.wake(&id);
        });
    }

    fn tell_result(&self, id: &str, text: &str) {
        self.tell(
            id,
            "session.inbox.enqueued",
            json!({ "sessionID": id, "inboxID": format!("msg_stub{}", self.next()),
                    "item": { "type": "synthetic", "payload": { "text": text } } }),
        );
    }

    /// Whether the run goes on: a refusal or a stop ends it.
    fn asked(
        &self,
        session: &str,
        assistant: &str,
        form: bool,
        control: &Control,
        stop: &AtomicBool,
        subagent: Option<(&str, &str)>,
    ) -> Asked {
        let ask = format!("{}_{}", if form { "frm" } else { "per" }, self.next());
        let owner = if let Some((child, _)) = subagent {
            child.to_string()
        } else if control.child {
            let child = format!("ses_stubchild{}", self.next());
            self.born(&child, session);
            child
        } else {
            session.to_string()
        };
        let (answer, answered) = channel();
        let request = if form {
            json!({ "id": ask, "sessionID": owner, "title": "Questions", "fields": [{
                "key": "q0", "title": "Stub", "description": "Proceed?", "type": "string",
                "options": [{ "value": "yes", "label": "Yes" }],
            }] })
        } else {
            let action = control.ask_action.as_deref().unwrap_or("shell");
            let resources = if let Some(res) = control.ask_resource.as_deref() {
                vec![res]
            } else if action == "shell" {
                vec![control.ask_command.as_deref().unwrap_or("echo stub")]
            } else {
                vec!["*"]
            };
            json!({ "id": ask, "sessionID": owner, "action": action, "resources": resources,
                    "source": { "type": "tool", "messageID": assistant,
                        "id": subagent.map_or_else(|| format!("call_{ask}"), |(_, call)| call.to_string()) } })
        };
        let (asked, asker) = (request.clone(), self.file(&owner));
        self.asks.lock().unwrap().insert(
            ask.clone(),
            Ask {
                owner,
                answer,
                request,
                form,
            },
        );
        if form {
            self.emit("form.created", json!({ "form": asked }));
        } else {
            self.emit("permission.asked", asked);
        }
        if control.aside {
            self.say(
                session,
                assistant,
                &format!("waiting on {ask}"),
                control,
                stop,
            );
        }
        let deadline =
            Instant::now() + Duration::from_secs(if subagent.is_some() { 120 } else { 30 });
        loop {
            match answered.recv_timeout(Duration::from_millis(50)) {
                Ok(true) => {
                    if control.child_gone {
                        let _ = std::fs::remove_file(&asker);
                    }
                    return Asked::Allowed;
                }
                // As 2.4.1: a refusal fails the tool and ends the run, interrupted.
                Ok(false) => {
                    self.tell(session, "session.tool.failed", json!({ "sessionID": session, "assistantMessageID": assistant,
                        "id": format!("call_{ask}"), "error": { "type": "aborted", "message": "The user declined this tool call" } }));
                    return Asked::Refused;
                }
                Err(RecvTimeoutError::Disconnected) => return Asked::Stopped,
                Err(RecvTimeoutError::Timeout) if stop.load(Ordering::SeqCst) => {
                    self.asks.lock().unwrap().remove(&ask);
                    return Asked::Stopped;
                }
                Err(RecvTimeoutError::Timeout) if Instant::now() > deadline => {
                    return Asked::Stopped;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn answer(
        &self,
        stream: TcpStream,
        owner: &str,
        ask: &str,
        allowed: bool,
        kind: &str,
        event: Value,
    ) {
        if self.control().lose_answer && !self.answer_lost.swap(true, Ordering::SeqCst) {
            respond(stream, 503, &json!({ "_tag": "UnavailableError" }));
            return self.drop_streams();
        }
        let waiting = {
            let mut asks = self.asks.lock().unwrap();
            match asks.get(ask) {
                Some(waiting) if waiting.owner == owner => asks.remove(ask),
                _ => None,
            }
        };
        let Some(waiting) = waiting else {
            if kind.starts_with("form.") {
                return conflict(stream, "FormAlreadySettledError", ask);
            }
            let body = json!({ "_tag": "NotFoundError", "message": format!("No pending request {ask} in {owner}") });
            return respond(stream, 404, &body);
        };
        self.emit(kind, event);
        respond_empty(stream);
        let _ = waiting.answer.send(allowed);
    }

    /// As 2.4.1: a running session's run stops, dropping its asks with no reply; an idle one's
    /// stop is a no-op. Answered once the run has ended.
    fn interrupt(self: &Arc<Self>, stream: TcpStream, id: &str) {
        let control = self.control();
        std::thread::sleep(control.abort_delay);
        let stop = {
            let mut live = self.live.lock().unwrap();
            let session = live.entry(id.to_string()).or_default();
            session.pending = false;
            session.running.then(|| session.stop.clone())
        };
        let Some(stop) = stop else {
            return respond(stream, 200, &json!({ "interrupted": false }));
        };
        if control.late_ask {
            self.emit(
                "permission.asked",
                json!({ "id": format!("per_{}", self.next()), "sessionID": id,
                "action": "shell", "resources": ["echo stub"] }),
            );
        }
        if stop.swap(true, Ordering::SeqCst) {
            return respond(stream, 200, &json!({ "interrupted": false }));
        }
        let mut live = self.live.lock().unwrap();
        while live.get(id).is_some_and(|l| l.running) {
            live = self
                .ended
                .wait_timeout(live, Duration::from_secs(5))
                .unwrap()
                .0;
        }
        drop(live);
        if control.job {
            self.job_ends(id);
        }
        respond(stream, 200, &json!({ "interrupted": true }))
    }

    fn stopped(self: &Arc<Self>, id: &str, stop: &AtomicBool, step: Option<&str>) {
        if stop.load(Ordering::SeqCst) {
            self.asks.lock().unwrap().retain(|_, ask| ask.owner != id);
            if let Some(step) = step {
                self.step_failed(id, step, &aborted());
            }
            self.end(
                id,
                "interrupted",
                json!({ "sessionID": id, "reason": "user" }),
            );
        } else {
            self.end(
                id,
                "failed",
                json!({ "sessionID": id, "error": { "type": "timeout", "message": "no answer" } }),
            );
        }
    }

    fn end(self: &Arc<Self>, id: &str, outcome: &str, event: Value) {
        let kind = format!("session.execution.{outcome}");
        let order = self.publishing.lock().unwrap();
        let committed = self.commit(id, |session, end| {
            // WHY: as 2.4.1, an end is stored as an `idle` message under its event's id, but a `shutdown` one is not.
            if event["reason"] != "shutdown" {
                let mut idle = json!({ "id": format!("msg_{end}"), "type": "idle", "outcome": outcome,
                    "time": { "created": now() } });
                if !event["error"].is_null() {
                    idle["error"] = event["error"].clone();
                }
                list(session, "messages").push(idle);
            }
            Some((event, ()))
        });
        let again = {
            let mut live = self.live.lock().unwrap();
            let session = live.entry(id.to_string()).or_default();
            session.running = false;
            std::mem::take(&mut session.pending)
        };
        if let Some((record, ())) = committed {
            self.send(&kind, record);
        }
        drop(order);
        self.ended.notify_all();
        if again {
            self.wake(id);
        }
    }

    fn born(&self, child: &str, parent: &str) {
        replace(
            &self.file(child),
            &json!({ "prompts": [], "messages": [], "inbox": [], "seq": 0 }),
        );
        self.tell(
            child,
            "session.created",
            json!({ "sessionID": child, "parentID": parent }),
        );
    }

    fn tell(&self, session: &str, kind: &str, data: Value) {
        self.publish(session, kind, |_, _| data);
    }

    fn publish(&self, session: &str, kind: &str, change: impl FnOnce(&mut Value, &str) -> Value) {
        self.publish_if(session, kind, |stored, event| {
            Some((change(stored, event), ()))
        });
    }

    // WHY: as 2.4.1, one step stores an event's effect and its sequence, and only then does the event go out,
    // one at a time.
    fn publish_if<T>(
        &self,
        session: &str,
        kind: &str,
        change: impl FnOnce(&mut Value, &str) -> Option<(Value, T)>,
    ) -> Option<T> {
        let _order = self.publishing.lock().unwrap();
        let (record, out) = self.commit(session, change)?;
        self.send(kind, record);
        Some(out)
    }

    fn commit<T>(
        &self,
        session: &str,
        change: impl FnOnce(&mut Value, &str) -> Option<(Value, T)>,
    ) -> Option<(Value, T)> {
        let event = self.next().to_string();
        self.edit(session, |stored| {
            let (data, out) = change(stored, &event)?;
            let seq = stored["seq"].as_u64().unwrap_or(0) + 1;
            stored["seq"] = json!(seq);
            let durable = json!({ "aggregateID": session, "seq": seq, "version": 1 });
            let record = json!({ "id": format!("evt_{event}"), "created": now(), "data": data, "durable": durable });
            Some((record, out))
        })?
    }

    fn emit(&self, kind: &str, data: Value) {
        let record =
            json!({ "id": format!("evt_{}", self.next()), "created": now(), "data": data });
        self.send(kind, record);
    }

    fn drop_streams(&self) {
        for stream in self.subscribers.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn send(&self, kind: &str, mut record: Value) {
        record["type"] = json!(kind);
        let mut subscribers = self.subscribers.lock().unwrap();
        let mut cut = self.cut.lock().unwrap();
        if cut.as_deref() == Some(kind) {
            *cut = None;
            drop(subscribers);
            return self.drop_streams();
        }
        let record = format!("data: {record}\n\n");
        subscribers.retain_mut(|s| s.write_all(record.as_bytes()).is_ok());
    }

    fn next(&self) -> u64 {
        let n = self.ids.fetch_add(1, Ordering::SeqCst);
        (now() * 1000) + n
    }

    fn keyed(&self) -> Vec<String> {
        self.credentials()
            .iter()
            .filter_map(|c| c["integrationID"].as_str().map(str::to_string))
            .collect()
    }

    fn unknown_model(&self, model: &Value) -> Option<String> {
        let provider = model.get("providerID")?.as_str()?;
        let id = model.get("id")?.as_str()?;
        let served = match provider {
            "opencode" => MODELS.contains(&id),
            _ => self.keyed().iter().any(|p| p == provider) && id == KEYED_MODEL,
        };
        (!served).then(|| format!("Model not found: {provider}/{id}"))
    }

    fn control(&self) -> Control {
        let control: Value = std::fs::read(self.root.join("control.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or(Value::Null);
        let ms = |key: &str| Duration::from_millis(control[key].as_u64().unwrap_or(0));
        let on = |key: &str| control[key].as_bool().unwrap_or(false);
        Control {
            shell: false,
            start: ms("start"),
            reply: ms("reply"),
            abort_delay: ms("abortDelay"),
            ask: on("ask"),
            ask_action: control["askAction"].as_str().map(str::to_string),
            ask_command: control["askCommand"].as_str().map(str::to_string),
            ask_resource: control["askResource"].as_str().map(str::to_string),
            question: on("question"),
            aside: on("aside"),
            child: on("child"),
            child_gone: on("childGone"),
            subagent: on("subagent"),
            late_ask: on("lateAsk"),
            job: on("job"),
            subagents_job: on("subagentsJob"),
            compact: ms("compact"),
            interleaved: on("interleaved"),
            unclosed: on("unclosed"),
            call_mid_text: on("callMidText"),
            thinks: on("thinks"),
            fail: control["fail"].as_str().map(str::to_string),
            cut: control["cut"].as_str().map(str::to_string),
            mid_text: ms("midText"),
            partial: on("partial"),
            busy: on("busy"),
            deaf: on("deaf"),
            idle_cut: on("idleCut"),
            lose_answer: on("loseAnswer"),
            parks: on("parks"),
            fails_unread: on("failsUnread"),
            late_cancels: ms("lateCancels"),
            slow_cancels: ms("slowCancels"),
            refuses_cancels: on("refusesCancels"),
            refuses_permission_patch: on("refusesPermissionPatch"),
            cut_command: on("cutCommand"),
            command_answer: ms("commandAnswer"),
            agent: control["agent"].as_str().unwrap_or("build").to_string(),
            events: control["events"].as_str().unwrap_or_default().to_string(),
            active_waits_for_end: on("activeWaitsForEnd"),
            inbox_waits_for_delivery: on("inboxWaitsForDelivery"),
        }
    }

    fn credentials(&self) -> Vec<Value> {
        std::fs::read(self.root.join("credentials.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn edit_credentials(&self, edit: impl FnOnce(&mut Vec<Value>)) {
        let _lock = self.lock().expect("lock the store");
        let mut all = self.credentials();
        edit(&mut all);
        replace(&self.root.join("credentials.json"), &json!(all));
    }

    // WHY: a file lock, not a mutex: a retired server keeps its sessions while its replacement serves the same store.
    fn lock(&self) -> std::io::Result<File> {
        let lock = File::create(self.root.join("store.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn file(&self, id: &str) -> PathBuf {
        self.root.join("sessions").join(format!("{id}.json"))
    }

    fn load(&self, id: &str) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(self.file(id)).ok()?).ok()
    }

    fn edit<T>(&self, id: &str, edit: impl FnOnce(&mut Value) -> T) -> Option<T> {
        let _lock = self.lock().ok()?;
        let mut session = self.load(id)?;
        let edited = edit(&mut session);
        replace(&self.file(id), &session);
        Some(edited)
    }

    fn effective_permissions(&self, id: &str) -> Vec<Value> {
        let defaults = [
            json!({ "action": "*", "resource": "*", "effect": "allow" }),
            json!({ "action": "read", "resource": "*.env", "effect": "ask" }),
            json!({ "action": "read", "resource": "*.env.*", "effect": "ask" }),
            json!({ "action": "read", "resource": "*.env.example", "effect": "allow" }),
        ];
        let session_rules = self
            .load(id)
            .and_then(|session| {
                session
                    .get("permissions")
                    .and_then(Value::as_array)
                    .or_else(|| {
                        session
                            .pointer("/createBody/permissions")
                            .and_then(Value::as_array)
                    })
                    .cloned()
            })
            .unwrap_or_default();
        defaults
            .into_iter()
            .chain(load_user_config_rules())
            .chain(session_rules)
            .collect()
    }

    fn eval_prompt_tool(
        &self,
        id: &str,
        asked: &str,
        assistant: &str,
        control: &Control,
        stop: &AtomicBool,
    ) -> Option<EvalOutcome> {
        if let Some(raw_url) = asked.strip_prefix("E2E_EVAL_REDIRECT:") {
            let url = normalize_redirect_url(raw_url.trim());
            let rules = self.effective_permissions(id);
            let effect = opencode_eval_permission(&rules, "webfetch", &url);
            return Some(EvalOutcome::Reply(if effect == "deny" {
                format!("EVAL_REDIRECT:DENY:{url}")
            } else {
                format!("EVAL_REDIRECT:PASS:{url}")
            }));
        }
        let spec = asked.strip_prefix("E2E_EVAL_TOOL:")?.trim();
        let (action, resource) = spec.split_once('|')?;
        let rules = self.effective_permissions(id);
        let effect = opencode_eval_permission(&rules, action, resource);
        match effect {
            "deny" => Some(EvalOutcome::Reply(format!("EVAL:DENY:{action}:{resource}"))),
            "allow" => Some(EvalOutcome::Reply(format!(
                "EVAL:ALLOW:{action}:{resource}"
            ))),
            _ => {
                let mut ask_control = control.clone();
                ask_control.ask_action = Some(action.to_string());
                ask_control.ask_resource = Some(resource.to_string());
                match self.asked(id, assistant, false, &ask_control, stop, None) {
                    Asked::Allowed => Some(EvalOutcome::Reply(format!(
                        "EVAL:ASK_ALLOWED:{action}:{resource}"
                    ))),
                    Asked::Refused => Some(EvalOutcome::Refused),
                    Asked::Stopped => Some(EvalOutcome::Stopped),
                }
            }
        }
    }
}

enum EvalOutcome {
    Reply(String),
    Refused,
    Stopped,
}

// WHY: OpenCode checks redirect URLs against `new URL(location, url).href`, which lowercases scheme and host, canonicalizes IPv6, and drops default ports.
fn normalize_redirect_url(raw: &str) -> String {
    let Some((scheme, after_scheme)) = raw.split_once("://") else {
        return raw.to_string();
    };
    let scheme = scheme.to_ascii_lowercase();
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, tail) = after_scheme.split_at(auth_end);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, rest)) => (format!("{user}@"), rest),
        None => (String::new(), authority),
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        if let Some((addr, after_bracket)) = rest.split_once(']') {
            let norm_host = addr.parse::<std::net::Ipv6Addr>().map_or_else(
                |_| format!("[{}]", addr.to_ascii_lowercase()),
                |ip| format!("[{ip}]"),
            );
            (norm_host, after_bracket.strip_prefix(':'))
        } else {
            (hostport.to_ascii_lowercase(), None)
        }
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (hostport.to_ascii_lowercase(), None)
    };
    let port_str = match (scheme.as_str(), port) {
        ("http", Some("80")) | ("https", Some("443")) | (_, None) => String::new(),
        (_, Some(p)) => format!(":{p}"),
    };
    let path_tail = if tail.is_empty() { "/" } else { tail };
    format!("{scheme}://{userinfo}{host}{port_str}{path_tail}")
}

fn opencode_ignores_case(action: &str) -> bool {
    cfg!(target_os = "macos") && matches!(action, "external_directory" | "read" | "edit")
}

// WHY: mirrors anomalyco/opencode@v2.4.2 packages/core/src/util/wildcard.ts Wildcard.match.
fn opencode_wildcard_match(input: &str, pattern: &str, ignore_case: bool) -> bool {
    let norm_in = input.replace('\\', "/");
    let norm_pat = pattern.replace('\\', "/");
    let (in_s, pat_s) = if cfg!(windows) || ignore_case {
        (norm_in.to_ascii_lowercase(), norm_pat.to_ascii_lowercase())
    } else {
        (norm_in, norm_pat)
    };
    if let Some(prefix) = pat_s.strip_suffix(" *") {
        if wildcard_chars(in_s.as_str(), prefix) {
            return true;
        }
        let with_space = format!("{prefix} *");
        return wildcard_chars(in_s.as_str(), &with_space);
    }
    wildcard_chars(in_s.as_str(), pat_s.as_str())
}

fn wildcard_chars(text: &str, pat: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn opencode_eval_permission<'a>(rules: &'a [Value], action: &str, resource: &str) -> &'a str {
    let ignore_case = opencode_ignores_case(action);
    rules
        .iter()
        .rev()
        .find(|r| {
            let a = r.get("action").and_then(Value::as_str).unwrap_or_default();
            let res = r
                .get("resource")
                .and_then(Value::as_str)
                .unwrap_or_default();
            opencode_wildcard_match(action, a, false)
                && opencode_wildcard_match(resource, res, ignore_case)
        })
        .and_then(|r| r.get("effect").and_then(Value::as_str))
        .unwrap_or("ask")
}

enum Asked {
    Allowed,
    Refused,
    Stopped,
}

#[derive(Clone)]
struct Control {
    shell: bool,
    start: Duration,
    reply: Duration,
    abort_delay: Duration,
    ask: bool,
    ask_action: Option<String>,
    ask_command: Option<String>,
    ask_resource: Option<String>,
    question: bool,
    aside: bool,
    child: bool,
    child_gone: bool,
    subagent: bool,
    late_ask: bool,
    job: bool,
    subagents_job: bool,
    compact: Duration,
    interleaved: bool,
    unclosed: bool,
    call_mid_text: bool,
    thinks: bool,
    fail: Option<String>,
    cut: Option<String>,
    mid_text: Duration,
    partial: bool,
    busy: bool,
    deaf: bool,
    idle_cut: bool,
    lose_answer: bool,
    parks: bool,
    fails_unread: bool,
    late_cancels: Duration,
    slow_cancels: Duration,
    refuses_cancels: bool,
    refuses_permission_patch: bool,
    cut_command: bool,
    command_answer: Duration,
    agent: String,
    events: String,
    active_waits_for_end: bool,
    inbox_waits_for_delivery: bool,
}

impl Control {
    fn told_by(&self, prompt: &str) -> Self {
        let ask_cmd = prompt
            .split_once("E2E_ASK_CMD:")
            .map(|(_, rest)| rest.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            shell: prompt.contains("E2E_LONG"),
            ask: self.ask || prompt.contains("E2E_ASKS") || ask_cmd.is_some(),
            ask_command: ask_cmd.or_else(|| self.ask_command.clone()),
            mid_text: match prompt.contains("E2E_WRITES") {
                true => Duration::from_secs(30),
                false => self.mid_text,
            },
            ..self.clone()
        }
    }
}

// WHY: reads take no lock, so each must find the old file or the new one, never a half-written one.
fn replace(path: &Path, value: &Value) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, value.to_string()).expect("write the store");
    std::fs::rename(&tmp, path).expect("replace the store");
}

fn stub_integration() -> Value {
    json!({ "id": "stubauth", "name": "Stub Auth", "connections": [], "methods": [
        { "type": "key" },
        { "id": "device", "type": "oauth", "label": "Sign in with Stub Auth" },
    ] })
}

fn aborted() -> Value {
    json!({ "type": "aborted", "message": "Step interrupted" })
}

fn list<'a>(stored: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    stored[key].as_array_mut().expect("a stored list")
}

fn stored<'a>(session: &'a mut Value, message: &str) -> &'a mut Value {
    list(session, "messages")
        .iter_mut()
        .find(|m| m["id"] == message)
        .expect("a stored message")
}

/// Sleeps unless the run is stopped first; false once stopped.
fn pause(delay: Duration, stop: &AtomicBool) -> bool {
    let until = Instant::now() + delay;
    while Instant::now() < until {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    !stop.load(Ordering::SeqCst)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as u64
}

fn base64(raw: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = raw.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn read_request(stream: &TcpStream, auth: &str) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let method = words.next()?.to_string();
    let target = words.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (path, query) = (path.to_string(), query.to_string());
    let mut length = 0;
    let mut authorized = false;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") && value.trim() == auth {
                authorized = true;
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        query,
        authorized,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

fn respond(mut stream: TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        409 => "Conflict",
        503 => "Service Unavailable",
        _ => "Not Found",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn respond_empty(mut stream: TcpStream) {
    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
}

fn conflict(stream: TcpStream, tag: &str, id: &str) {
    respond(
        stream,
        409,
        &json!({ "_tag": tag, "id": id, "message": format!("Conflict on {id}") }),
    )
}

fn not_found(stream: TcpStream, id: &str) {
    let body = json!({ "_tag": "SessionNotFoundError", "sessionID": id, "message": format!("Session not found: {id}") });
    respond(stream, 404, &body)
}

fn load_user_config_rules() -> Vec<Value> {
    let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    else {
        return Vec::new();
    };
    ["opencode.json", "opencode.jsonc"]
        .into_iter()
        .filter_map(|name| std::fs::read_to_string(dir.join("opencode").join(name)).ok())
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
        .flat_map(parse_user_config_doc)
        .collect()
}

fn parse_user_config_doc(doc: Value) -> Vec<Value> {
    let from_permission = doc
        .get("permission")
        .map(parse_permission_block)
        .unwrap_or_default();
    let from_permissions = doc
        .get("permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    from_permission
        .into_iter()
        .chain(from_permissions)
        .collect()
}

fn parse_permission_block(perm: &Value) -> Vec<Value> {
    if let Some(eff) = perm.as_str() {
        return vec![json!({ "action": "*", "resource": "*", "effect": eff })];
    }
    perm.as_object()
        .into_iter()
        .flatten()
        .flat_map(|(act, val)| {
            let act = if act == "bash" { "shell" } else { act.as_str() };
            parse_permission_entry(act, val)
        })
        .collect()
}

fn parse_permission_entry(act: &str, val: &Value) -> Vec<Value> {
    if let Some(eff) = val.as_str() {
        return vec![json!({ "action": act, "resource": "*", "effect": eff })];
    }
    val.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(res, eff)| {
            eff.as_str()
                .map(|eff| json!({ "action": act, "resource": res, "effect": eff }))
        })
        .collect()
}
