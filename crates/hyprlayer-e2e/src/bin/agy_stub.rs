use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const VERSION: &str = "1.6.4";
const DEFAULT_MODEL: &str = "gemini-4-neon";
const DEFAULT_EFFORT: &str = "high";
const DEFAULT_MODE: &str = "default";
const STOP_NOTE_START: &str = "The user stopped the previous request before it finished.";
const WRITING: [&str; 4] = ["One, tw", "o, thr", "ee, fo", "ur."];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => println!("{}", version()),
        Some("--fail-stage-guard") => std::process::exit(1),
        Some("models") => run_models(),
        Some("login") => run_login(&args[1..]),
        Some("acp") => run_acp(&args[1..]),
        Some("conversations") => {
            let _ = hyprlayer_e2e::launch_capture::begin_launch(
                &root(),
                "antigravity-clean",
                &args,
                None,
            );
            run_conversations(&args[1..]);
        }
        _ => {
            let _ = hyprlayer_e2e::launch_capture::begin_launch(
                &root(),
                "antigravity-terminal",
                &args,
                None,
            );
        }
    }
}

fn version() -> String {
    fs::read_to_string(control_dir().join("version"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| VERSION.to_string())
}

fn run_conversations(args: &[String]) {
    if args.first().map(String::as_str) != Some("clean") {
        return;
    }
    let after_sep = args
        .iter()
        .position(|arg| arg == "--")
        .and_then(|idx| args.get(idx + 1))
        .map(String::as_str);
    let Some(id) = after_sep else {
        std::process::exit(1);
    };
    let control = control_dir();
    let _ = fs::remove_file(control.join("sessions").join(format!("{id}.json")));
    let _ = fs::create_dir_all(&control);
    append_locked(&control.join("cleaned.jsonl"), &json!(id).to_string());
}

fn root() -> PathBuf {
    let exe = std::env::current_exe().expect("stub executable path");
    exe.parent()
        .and_then(Path::parent)
        .expect("sandbox root")
        .to_path_buf()
}

fn control_dir() -> PathBuf {
    root().join("agy-control")
}

fn probe_mode() -> String {
    fs::read_to_string(control_dir().join("probe-mode"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn run_login(args: &[String]) {
    if !matches!(args, [flag] if flag == "--status") {
        return;
    }
    match probe_mode().as_str() {
        "signed_out" => {
            eprintln!("Error: not signed in; run 'agy login' to sign in");
            std::process::exit(1);
        }
        "error" => {
            eprintln!("Error: dial tcp: network unreachable");
            std::process::exit(2);
        }
        _ => {
            println!("Signed in as stub@example.com (Google OAuth).");
        }
    }
}

fn run_models() {
    match probe_mode().as_str() {
        "signed_out" => {
            eprintln!(
                "Error: Please sign in to view available models. Launch the CLI without arguments to sign in."
            );
            std::process::exit(1);
        }
        "error" => {
            eprintln!("Error: dial tcp: network unreachable");
            std::process::exit(1);
        }
        _ => {
            println!("Fetching available models...");
            println!("gemini-4-neon-high\tGemini Neon (High)");
            println!("gemini-4-neon-low\tGemini Neon (Low)");
            println!("gemini-4-carbon-low\tGemini Carbon (Low)");
            println!("gemini-4-carbon-medium\tGemini Carbon (Medium)");
            println!("gemini-pro-orchestrator-neon\tOrchestrator (Neon)");
        }
    }
}

fn run_acp(args: &[String]) {
    let control = control_dir();
    let _ = fs::create_dir_all(control.join("sessions"));
    let (bypass, add_dirs) = parse_acp_args(args);
    let full_args: Vec<String> = std::env::args().skip(1).collect();
    let capture =
        hyprlayer_e2e::launch_capture::begin_launch(&root(), "antigravity", &full_args, None);
    record_launch(&control, args, bypass, &add_dirs);
    if control.join("exit-early").is_file() {
        std::process::exit(1);
    }

    let (tx, rx) = mpsc::channel::<Value>();
    let req_log = control.join("requests.jsonl");
    std::thread::spawn(move || {
        let mut recorded_prompt = false;
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if !line.trim().is_empty() {
                append_locked(&req_log, &line);
            }
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if let Some(handle) = &capture
                    && let Some(method) = value.get("method").and_then(Value::as_str)
                {
                    let keep = matches!(
                        method,
                        "initialize"
                            | "session/new"
                            | "session/load"
                            | "session/fork"
                            | "session/set_mode"
                            | "session/set_model"
                            | "session/set_config_option"
                    ) || (method == "session/prompt" && !recorded_prompt);
                    if keep {
                        if method == "session/prompt" {
                            recorded_prompt = true;
                        }
                        handle.record_message(&value);
                    }
                }
                if tx.send(value).is_err() {
                    break;
                }
            }
        }
    });

    let mut state = AcpState::new(control, bypass, add_dirs);
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(msg) => {
                if msg.get("method").and_then(Value::as_str) == Some("session/prompt") {
                    let mut prompts = vec![msg];
                    let mut trailing = Vec::new();
                    let deadline = Instant::now() + Duration::from_millis(20);
                    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                        if remaining.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(remaining) {
                            Ok(next)
                                if next.get("method").and_then(Value::as_str)
                                    == Some("session/prompt") =>
                            {
                                prompts.push(next);
                            }
                            Ok(next) => {
                                trailing.push(next);
                                break;
                            }
                            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                                break;
                            }
                        }
                    }
                    if prompts.len() > 1 {
                        prompts.rotate_right(1);
                        if state.active_turn.is_none() {
                            if let Some(last) = prompts.pop() {
                                for prompt in prompts {
                                    state.supersede_concurrent_prompt(prompt);
                                }
                                state.handle_message(last);
                            }
                        } else {
                            for prompt in prompts {
                                state.handle_message(prompt);
                            }
                        }
                    } else if let Some(prompt) = prompts.pop() {
                        state.handle_message(prompt);
                    }
                    for next in trailing {
                        state.handle_message(next);
                    }
                } else {
                    state.handle_message(msg);
                }
            }
            Err(RecvTimeoutError::Timeout) => state.finish_released(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn parse_acp_args(args: &[String]) -> (bool, Vec<PathBuf>) {
    let mut bypass = false;
    let mut add_dirs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dangerously-skip-permissions" => {
                bypass = true;
                i += 1;
            }
            "--add-dir" => {
                if let Some(dir) = args.get(i + 1) {
                    add_dirs.push(PathBuf::from(dir));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            other => {
                if let Some(dir) = other.strip_prefix("--add-dir=") {
                    add_dirs.push(PathBuf::from(dir));
                }
                i += 1;
            }
        }
    }
    (bypass, add_dirs)
}

fn record_launch(control: &Path, args: &[String], bypass: bool, add_dirs: &[PathBuf]) {
    let mut env_keys: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    env_keys.sort();
    let launch = json!({
        "argv": args,
        "bypass": bypass,
        "addDirs": add_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "envKeys": env_keys,
    });
    append_locked(&control.join("launches.jsonl"), &launch.to_string());
    if let Ok(session) = std::env::var("HYPRLAYER_SESSION_ID")
        && !session.is_empty()
    {
        let dir = root().join("agent-control").join(session);
        let _ = fs::create_dir_all(&dir);
        let env: String = std::env::vars()
            .filter(|(key, _)| key.starts_with("HYPRLAYER_"))
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect();
        let _ = fs::write(dir.join("env"), env);
    }
}

fn append_locked(path: &Path, line: &str) {
    let lock_path = path.with_extension("lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = lock {
        let _ = f.lock();
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
    drop(lock);
}

fn mint_session_id(control: &Path) -> String {
    let lock_path = control.join("next-session.lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = lock {
        let _ = f.lock();
    }
    let counter_path = control.join("next-session-id");
    let next = fs::read_to_string(&counter_path)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    let _ = fs::write(&counter_path, next.to_string());
    drop(lock);
    format!("00000000-0000-4000-8000-{next:012}")
}

enum PermKind {
    AskAllow,
    AskDeny,
    AskThenSteer,
    CancelWithAsk,
    HookAsk,
    NamelessThenPush,
    McpRead,
    LeadWrite { path: String },
    LeadBackstop { write_path: Option<String> },
}

enum ActiveTurn {
    Writing {
        prompt_rpc_id: Value,
        first_text: String,
        msg_id: String,
        rest: VecDeque<&'static str>,
        steers: Vec<String>,
        held: bool,
        background: Option<String>,
    },
    CommandRunning {
        prompt_rpc_id: Value,
        call_id: String,
        prompt_text: String,
    },
    Refused {
        prompt_rpc_id: Value,
        prompt_text: String,
    },
    WaitingPermission {
        prompt_rpc_id: Value,
        ask_rpc_id: Value,
        call_id: String,
        kind: PermKind,
        prompt_text: String,
    },
    WaitingQuestion {
        prompt_rpc_id: Value,
        ask_rpc_id: Value,
        call_id: String,
        prompt_text: String,
        reply_prefix: &'static str,
    },
}

enum HookDecision {
    Allow,
    Deny(String),
    ForceAsk,
}

struct AcpState {
    control: PathBuf,
    bypass: bool,
    add_dirs: Vec<PathBuf>,
    session_id: String,
    cwd: String,
    mode: String,
    model: String,
    effort: String,
    system_prompt: Option<String>,
    load_system_prompt: Option<String>,
    mcp_servers: Vec<String>,
    turns: Vec<(String, String)>,
    running: Vec<String>,
    unfinished: Vec<String>,
    next_call_id: u64,
    next_server_rpc_id: u64,
    next_msg_id: u64,
    refuse_next_mode: bool,
    keeps_trying: Option<(String, String)>,
    active_turn: Option<ActiveTurn>,
    hung: bool,
}

impl AcpState {
    fn new(control: PathBuf, bypass: bool, add_dirs: Vec<PathBuf>) -> Self {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            control,
            bypass,
            add_dirs,
            session_id: String::new(),
            cwd,
            mode: if bypass {
                "auto".to_string()
            } else {
                DEFAULT_MODE.to_string()
            },
            model: DEFAULT_MODEL.to_string(),
            effort: DEFAULT_EFFORT.to_string(),
            system_prompt: None,
            load_system_prompt: None,
            mcp_servers: Vec::new(),
            turns: Vec::new(),
            running: Vec::new(),
            unfinished: Vec::new(),
            next_call_id: 0,
            next_server_rpc_id: 0,
            next_msg_id: 0,
            refuse_next_mode: false,
            keeps_trying: None,
            active_turn: None,
            hung: false,
        }
    }

    fn alloc_call_id(&mut self, prefix: &str) -> String {
        self.next_call_id += 1;
        format!("{prefix}-{}", self.next_call_id)
    }

    fn alloc_server_rpc_id(&mut self) -> Value {
        self.next_server_rpc_id += 1;
        json!(format!("srv-{}", self.next_server_rpc_id))
    }

    fn alloc_msg_id(&mut self) -> String {
        self.next_msg_id += 1;
        format!("msg-{}", self.next_msg_id)
    }

    fn session_file(&self, sid: &str) -> PathBuf {
        self.control.join("sessions").join(format!("{sid}.json"))
    }

    fn save_session(&self) {
        if self.session_id.is_empty() {
            return;
        }
        let payload = json!({
            "sessionId": self.session_id,
            "cwd": self.cwd,
            "mode": self.mode,
            "model": self.model,
            "effort": self.effort,
            "systemPrompt": self.system_prompt,
            "lastLoadedSystemPrompt": self.load_system_prompt,
            "mcpServers": self.mcp_servers,
            "turns": self.turns,
            "unfinished": ([self.unfinished.as_slice(), self.running.as_slice()].concat()),
        });
        let _ = fs::write(self.session_file(&self.session_id), payload.to_string());
    }

    fn handle_message(&mut self, msg: Value) {
        if self.hung {
            return;
        }
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let id = msg.get("id").cloned();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            match method {
                "initialize" => self.handle_initialize(id),
                "session/new" => self.handle_session_new(id, &params),
                "session/load" => self.handle_session_load(id, &params),
                "session/fork" => self.handle_session_fork(id, &params),
                "session/set_mode" => self.handle_set_mode(id, &params),
                "session/set_model" => self.handle_set_model(id, &params),
                "session/set_config_option" => self.handle_set_config_option(id, &params),
                "session/prompt" => self.handle_prompt(id, &params),
                "session/cancel" => self.handle_cancel(),
                _ => {
                    if let Some(id) = id {
                        reply_ok(&id, json!({}));
                    }
                }
            }
        } else if msg.get("id").is_some() {
            self.handle_client_response(&msg);
        }
    }

    fn handle_initialize(&self, id: Option<Value>) {
        let Some(id) = id else { return };
        reply_ok(
            &id,
            json!({
                "protocolVersion": 1,
                "agentInfo": {
                    "name": "Antigravity ACP Server",
                    "version": version(),
                },
                "agentCapabilities": {
                    "loadSession": true,
                    "_meta": {
                        "antigravity": {
                            "systemPrompt": { "append": true },
                            "turnUsage": true,
                        }
                    }
                }
            }),
        );
    }

    fn handle_session_new(&mut self, id: Option<Value>, params: &Value) {
        let Some(id) = id else { return };
        self.session_id = mint_session_id(&self.control);
        if let Some(cwd) = params.get("cwd").and_then(Value::as_str) {
            self.cwd = cwd.to_string();
        }
        self.system_prompt = params
            .pointer("/_meta/antigravity/systemPrompt/append")
            .and_then(Value::as_str)
            .map(str::to_string);
        self.load_system_prompt = None;
        self.mcp_servers = extract_mcp_names(params);
        self.model = DEFAULT_MODEL.to_string();
        self.effort = DEFAULT_EFFORT.to_string();
        self.mode = if self.bypass {
            "auto".to_string()
        } else {
            DEFAULT_MODE.to_string()
        };
        self.turns.clear();
        self.running.clear();
        self.unfinished.clear();
        self.save_session();
        reply_ok(&id, self.session_descriptor());
        if fs::remove_file(self.control.join("crash-before-load")).is_ok() {
            std::process::exit(1);
        }
    }

    fn handle_session_load(&mut self, id: Option<Value>, params: &Value) {
        let Some(id) = id else { return };
        let Some(sid) = params.get("sessionId").and_then(Value::as_str) else {
            reply_err(&id, -32602, "missing sessionId");
            return;
        };
        let Ok(raw) = fs::read_to_string(self.session_file(sid)) else {
            reply_err(&id, -32001, "session not found");
            return;
        };
        let Ok(saved) = serde_json::from_str::<Value>(&raw) else {
            reply_err(&id, -32001, "corrupt session file");
            return;
        };
        self.session_id = sid.to_string();
        if let Some(cwd) = params
            .get("cwd")
            .and_then(Value::as_str)
            .or_else(|| saved.get("cwd").and_then(Value::as_str))
        {
            self.cwd = cwd.to_string();
        }
        self.system_prompt = saved
            .get("systemPrompt")
            .and_then(Value::as_str)
            .map(str::to_string);
        let append_prompt = params
            .pointer("/_meta/antigravity/systemPrompt/append")
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_meta = params.get("_meta").is_some_and(|v| !v.is_null());
        self.load_system_prompt = append_prompt.clone();
        append_locked(
            &self.control.join("loads.jsonl"),
            &json!({
                "sessionId": sid,
                "hasMeta": has_meta,
                "appendPrompt": append_prompt,
            })
            .to_string(),
        );
        let passed_mcp = extract_mcp_names(params);
        self.mcp_servers = if passed_mcp.is_empty() {
            saved
                .get("mcpServers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            passed_mcp
        };
        self.turns = saved
            .get("turns")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|pair| {
                        let items = pair.as_array()?;
                        Some((
                            items.first()?.as_str()?.to_string(),
                            items.get(1)?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.unfinished = saved
            .get("unfinished")
            .and_then(|open| serde_json::from_value(open.clone()).ok())
            .unwrap_or_default();

        for (step, (user, assistant)) in self.turns.iter().enumerate() {
            self.emit_update(json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": user },
            }));
            if !assistant.is_empty() {
                self.emit_update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": format!("step-{step}"),
                    "content": { "type": "text", "text": assistant },
                }));
            }
        }

        self.model = DEFAULT_MODEL.to_string();
        self.effort = DEFAULT_EFFORT.to_string();
        self.mode = if self.bypass {
            "auto".to_string()
        } else {
            DEFAULT_MODE.to_string()
        };
        self.save_session();
        reply_ok(&id, self.session_descriptor());
    }

    // WHY: as 1.6.5, a fork whose message id it does not find at this path keeps the whole conversation.
    fn handle_session_fork(&mut self, id: Option<Value>, params: &Value) {
        let Some(id) = id else { return };
        let sid = params["sessionId"].as_str().unwrap_or_default();
        let saved = fs::read_to_string(self.session_file(sid)).ok();
        let Some(mut fork) = saved.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) else {
            reply_err(&id, -32001, "session not found");
            return;
        };
        let after = params
            .pointer("/_meta/jetbrains/air/fork/messageId")
            .and_then(Value::as_str)
            .and_then(|step| step.strip_prefix("step-")?.parse::<usize>().ok());
        if let (Some(after), Some(turns)) = (after, fork["turns"].as_array_mut()) {
            turns.truncate(after + 1);
            fork["unfinished"] = json!([]);
        }
        let forked = mint_session_id(&self.control);
        fork["sessionId"] = json!(forked);
        let _ = fs::write(self.session_file(&forked), fork.to_string());
        reply_ok(&id, json!({ "sessionId": forked }));
    }

    fn handle_set_mode(&mut self, id: Option<Value>, params: &Value) {
        if self.refuse_next_mode {
            self.refuse_next_mode = false;
            if let Some(id) = id {
                reply_err(&id, -32000, "mode not permitted");
            }
            return;
        }
        if let Some(mode_id) = params.get("modeId").and_then(Value::as_str) {
            self.mode = mode_id.to_string();
            self.save_session();
            self.emit_update(json!({
                "sessionUpdate": "current_mode_update",
                "currentModeId": self.mode,
            }));
        }
        if let Some(id) = id {
            reply_ok(&id, json!({}));
        }
    }

    fn handle_set_model(&mut self, id: Option<Value>, params: &Value) {
        if let Some(model_id) = params.get("modelId").and_then(Value::as_str) {
            let (base, effort) = split_variant(model_id);
            self.model = base.to_string();
            if let Some(effort) = effort {
                self.effort = effort.to_string();
            }
            self.save_session();
            self.emit_update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": self.config_options(),
            }));
        }
        if let Some(id) = id {
            reply_ok(&id, json!({}));
        }
    }

    fn handle_set_config_option(&mut self, id: Option<Value>, params: &Value) {
        let config_id = params.get("configId").and_then(Value::as_str);
        let value = params.get("value").and_then(Value::as_str);
        if let (Some(config_id), Some(value)) = (config_id, value) {
            match config_id {
                "model" => self.model = value.to_string(),
                "thought_level" => self.effort = value.to_string(),
                "mode" => self.mode = value.to_string(),
                _ => {}
            }
            self.save_session();
            self.emit_update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": self.config_options(),
            }));
        }
        if let Some(id) = id {
            reply_ok(&id, json!({ "configOptions": self.config_options() }));
        }
    }

    fn handle_prompt(&mut self, id: Option<Value>, params: &Value) {
        let Some(id) = id else { return };
        let blocks = prompt_blocks(params);
        let noted = blocks.len() > 1 && blocks[0].starts_with(STOP_NOTE_START);
        let command = matches!(blocks.as_slice(), [only] if is_own_command(only));
        let text = blocks.last().cloned().unwrap_or_default();
        let refused = text.contains("E2E_INTERNAL_ERROR")
            || matches!(
                self.active_turn,
                Some(ActiveTurn::WaitingPermission { .. } | ActiveTurn::WaitingQuestion { .. })
            );
        if !refused {
            self.take_in(&text, noted, command);
        }

        match self.active_turn.take() {
            Some(ActiveTurn::Writing {
                prompt_rpc_id,
                first_text,
                msg_id,
                mut rest,
                mut steers,
                held,
                background,
            }) => {
                let answers = if refused {
                    reply_err(&id, -32603, "internal server error");
                    prompt_rpc_id
                } else {
                    reply_ok(
                        &prompt_rpc_id,
                        json!({
                            "stopReason": "end_turn",
                            "usage": { "inputTokens": 120, "outputTokens": 30 },
                        }),
                    );
                    steers.push(text);
                    id
                };
                if let Some(more) = rest.pop_front() {
                    self.emit_message_chunk(&msg_id, more);
                }
                if let Some(call_id) = background {
                    self.emit_update(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": "completed",
                        "rawOutput": { "output": "slept", "exit_code": 0 },
                    }));
                }
                self.active_turn = Some(ActiveTurn::Writing {
                    prompt_rpc_id: answers,
                    first_text,
                    msg_id,
                    rest,
                    steers,
                    held,
                    background: None,
                });
                if !held {
                    self.finish_writing();
                }
            }
            Some(ActiveTurn::CommandRunning {
                prompt_rpc_id,
                call_id,
                prompt_text,
            }) => {
                reply_ok(&prompt_rpc_id, json!({ "stopReason": "end_turn" }));
                self.turns.push((prompt_text, String::new()));
                self.active_turn = Some(ActiveTurn::CommandRunning {
                    prompt_rpc_id: id,
                    call_id,
                    prompt_text: text,
                });
            }
            Some(ActiveTurn::Refused {
                prompt_rpc_id,
                prompt_text,
            }) => {
                reply_ok(&prompt_rpc_id, json!({ "stopReason": "end_turn" }));
                self.turns.push((prompt_text, String::new()));
                self.start_prompt(id, text);
            }
            Some(
                waiting @ (ActiveTurn::WaitingPermission { .. }
                | ActiveTurn::WaitingQuestion { .. }),
            ) => {
                self.active_turn = Some(waiting);
                reply_err(&id, -32603, "waiting for a permission or question answer");
            }
            None if command => self.start_own_command(id, text),
            None => self.start_prompt(id, text),
        }
    }

    fn supersede_concurrent_prompt(&mut self, msg: Value) {
        let Some(id) = msg.get("id").cloned() else {
            return;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let blocks = prompt_blocks(&params);
        let noted = blocks.len() > 1 && blocks[0].starts_with(STOP_NOTE_START);
        let command = matches!(blocks.as_slice(), [only] if is_own_command(only));
        let text = blocks.last().cloned().unwrap_or_default();
        self.take_in(&text, noted, command);
        reply_ok(&id, json!({ "stopReason": "end_turn" }));
    }

    // WHY: as 1.6.4, a prompt cut before it finished stays open, and the next one the model reads carries it out
    // unless the note comes first as its own block, or the message itself asks to go on.
    fn take_in(&mut self, text: &str, noted: bool, command: bool) {
        append_locked(
            &self.control.join("prompts.jsonl"),
            &json!({
                "sessionId": self.session_id,
                "text": text,
                "noted": noted,
                "command": command,
            })
            .to_string(),
        );
        if noted {
            self.turns.push((STOP_NOTE_START.into(), String::new()));
        }
        if !command {
            let asks_to_go_on = text.to_ascii_lowercase().starts_with("carry on");
            for unfinished in std::mem::take(&mut self.unfinished) {
                if !noted || asks_to_go_on {
                    append_locked(
                        &self.control.join("carried-out.jsonl"),
                        &json!({ "stopped": unfinished, "by": text }).to_string(),
                    );
                }
            }
            self.running.push(text.to_string());
        }
        self.save_session();
    }

    fn cut_running(&mut self) {
        let cut = std::mem::take(&mut self.running);
        self.turns
            .extend(cut.iter().map(|text| (text.clone(), String::new())));
        self.unfinished.extend(cut);
        self.save_session();
    }

    fn start_own_command(&mut self, id: Value, text: String) {
        if text.starts_with("/compact") {
            self.start_command(id, text);
            return;
        }
        let reply = "usage-report".to_string();
        let msg_id = self.alloc_msg_id();
        self.emit_message_chunk(&msg_id, &reply);
        self.finish_simple_turn(&id, text, reply, 0, 0);
    }

    fn start_command(&mut self, prompt_rpc_id: Value, prompt_text: String) {
        let call_id = self.alloc_call_id("call");
        if !prompt_text.contains("E2E_SILENT") {
            self.emit_update(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": call_id,
                "name": "run_command",
                "status": "in_progress",
                "rawInput": { "CommandLine": "sleep 30 && echo slept" },
            }));
        }
        self.active_turn = Some(ActiveTurn::CommandRunning {
            prompt_rpc_id,
            call_id,
            prompt_text,
        });
    }

    fn start_prompt(&mut self, id: Value, text: String) {
        if text.starts_with("Name the coding request") {
            let reply = "Fix Login Redirect".to_string();
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 40, 5);
            return;
        }
        if text.starts_with("The user denied the previous tool call with this feedback:") {
            let reply = format!("heard-feedback: {text}");
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 180, 30);
            return;
        }
        if text.contains("E2E_NAMELESS_THEN_PUSH") {
            let raw_input = json!({ "arg": "anything" });
            self.open_permission_turn(id, text, "", raw_input, PermKind::NamelessThenPush);
            return;
        }
        if let Some(call) = extract_hook_args(&text, "E2E_KEEPS_TRYING ") {
            self.keeps_trying = Some(call);
        }
        if let Some((tool, arg)) = self.keeps_trying.clone() {
            let raw_input = hook_tool_args(&tool, &arg);
            self.open_permission_turn(id, text, &tool, raw_input, PermKind::HookAsk);
            return;
        }
        if let Some((tool, arg)) = extract_hook_args(&text, "E2E_HOOK_FAIL_OPEN ") {
            let raw_input = hook_tool_args(&tool, &arg);
            self.open_permission_turn(id, text, &tool, raw_input, PermKind::HookAsk);
            return;
        }
        if let Some((tool, arg)) = extract_hook_args(&text, "E2E_HOOK_EXIT1 ") {
            self.run_hook_prompt(id, text, &tool, &arg, true);
            return;
        }
        if text.contains("E2E_LEAD_PROMPT_ECHO") {
            let reply = json!({
                "newPrompt": self.system_prompt,
                "loadPrompt": self.load_system_prompt,
                "scratchEnv": std::env::var("HYPRLAYER_LEAD_SCRATCH").ok(),
                "compactOverride": std::env::var("AGY_CLI_AUTO_COMPACT_OVERRIDE").ok(),
                "bypass": self.bypass,
                "mode": self.mode,
            })
            .to_string();
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 120, 20);
            return;
        }
        if let Some(path) = extract_single_arg(&text, "E2E_LEAD_MISSING_GUARD_WRITE ") {
            self.run_lead_write_prompt(id, text, path, true);
            return;
        }
        if let Some(path) = extract_single_arg(&text, "E2E_LEAD_HOOK_WRITE ") {
            self.run_lead_write_prompt(id, text, path, false);
            return;
        }
        if let Some((tool, arg)) = extract_hook_args(&text, "E2E_LEAD_BACKSTOP_ASK ") {
            let raw_input = hook_tool_args(&tool, &arg);
            let write_path = is_write_tool(&tool).then_some(arg);
            self.open_permission_turn(
                id,
                text,
                &tool,
                raw_input,
                PermKind::LeadBackstop { write_path },
            );
            return;
        }
        if let Some((tag, question)) = extract_hook_args(&text, "E2E_LEAD_ASK_TAG ") {
            self.open_tagged_question_turn(id, text, &tag, &question);
            return;
        }
        if let Some(at) = text.find("E2E_LEAD_MODE_UPDATE") {
            let rest = text[at + "E2E_LEAD_MODE_UPDATE".len()..]
                .lines()
                .next()
                .unwrap_or("")
                .trim();
            let modes: Vec<&str> = rest.split_whitespace().collect();
            if modes.is_empty() {
                self.emit_update(json!({
                    "sessionUpdate": "current_mode_update",
                    "currentModeId": self.mode,
                }));
            } else {
                for mode in modes {
                    self.emit_update(json!({
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": mode,
                    }));
                }
            }
            let reply = "mode_updates_sent".to_string();
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 40, 10);
            return;
        }
        if let Some((tool, arg)) = extract_hook_args(&text, "E2E_HOOK_TEST ") {
            self.run_hook_prompt(id, text, &tool, &arg, false);
            return;
        }
        if text.contains("E2E_INTERNAL_ERROR") {
            reply_err(&id, -32603, "internal server error");
            return;
        }
        if text.contains("E2E_REFUSE_MODE") {
            self.refuse_next_mode = true;
            let reply = "refuse-mode-armed".to_string();
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 40, 10);
            return;
        }
        if text.contains("E2E_RECALL") {
            let said: Vec<&str> = self.turns.iter().map(|(said, _)| said.as_str()).collect();
            let reply = format!("earlier=[{}]", said.join(" | "));
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 40, 10);
            return;
        }
        if text.contains("E2E_STREAM") {
            self.run_stream_prompt(id, text);
            return;
        }
        if text.contains("E2E_ASK_ALLOW") {
            self.open_permission_turn(
                id,
                text,
                "run_command",
                json!({ "CommandLine": "echo allowed" }),
                PermKind::AskAllow,
            );
            return;
        }
        if text.contains("E2E_ASK_DENY") {
            self.open_permission_turn(
                id,
                text,
                "run_command",
                json!({ "CommandLine": "touch denied.txt" }),
                PermKind::AskDeny,
            );
            return;
        }
        if text.contains("E2E_QUESTION") {
            self.open_question_turn(id, text);
            return;
        }
        if text.contains("E2E_STEER_HOLD") {
            self.start_writing(id, text, ["counting...", " done."].into(), false);
            return;
        }
        if text.contains("E2E_WRITING") {
            self.start_writing(id, text, WRITING.into(), true);
            return;
        }
        if text.contains("E2E_COMMAND_RUNNING") || text.contains("E2E_SILENT") {
            self.start_command(id, text);
            return;
        }
        if text.contains("E2E_ASK_THEN_STEER") {
            self.open_permission_turn(
                id,
                text,
                "run_command",
                json!({ "CommandLine": "echo ask-then-steer" }),
                PermKind::AskThenSteer,
            );
            return;
        }
        if text.contains("E2E_CANCEL_WITH_ASK") {
            self.open_permission_turn(
                id,
                text,
                "run_command",
                json!({ "CommandLine": "sleep 60" }),
                PermKind::CancelWithAsk,
            );
            return;
        }
        if text.contains("E2E_MCP_READ") {
            self.open_permission_turn(
                id,
                text,
                "call_mcp_tool",
                json!({
                    "ServerName": "hyprlayer",
                    "ToolName": "whoami",
                    "Arguments": {},
                }),
                PermKind::McpRead,
            );
            return;
        }
        if text.contains("E2E_MODE_FLIP") {
            self.emit_update(json!({
                "sessionUpdate": "current_mode_update",
                "currentModeId": self.mode,
            }));
        }
        if text.contains("E2E_STATE") {
            let reply = format!(
                "model={} effort={} mode={} bypass={} sys={} mcp={}",
                self.model,
                self.effort,
                self.mode,
                self.bypass,
                self.system_prompt.is_some(),
                self.mcp_servers.join(","),
            );
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&id, text, reply, 120, 20);
            return;
        }

        let reply = format!("echo: {text}");
        let msg_id = self.alloc_msg_id();
        self.emit_message_chunk(&msg_id, &reply);
        self.finish_simple_turn(&id, text, reply, 100, 20);
    }

    fn run_stream_prompt(&mut self, id: Value, text: String) {
        self.emit_update(json!({
            "sessionUpdate": "session_info_update",
            "title": "Streamed Agy Title",
        }));
        self.emit_update(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "Checking files " },
        }));
        self.emit_update(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "before editing." },
        }));

        let read_id = self.alloc_call_id("read");
        self.emit_update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": read_id,
            "name": "read_file",
            "title": "Read README.md",
            "status": "in_progress",
            "rawInput": { "Path": "README.md", "StartLine": 1, "EndLine": 10 },
        }));
        self.emit_update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": read_id,
            "status": "completed",
            "content": [{ "type": "content", "content": { "type": "text", "text": "# demo\n" } }],
        }));

        let edit_id = self.alloc_call_id("edit");
        self.emit_update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": edit_id,
            "name": "edit_file",
            "title": "Edit README.md",
            "status": "in_progress",
            "rawInput": {
                "Path": "README.md",
                "Target": "# demo",
                "Replacement": "# demo updated",
            },
            "content": [{
                "type": "diff",
                "path": "README.md",
                "oldText": "# demo",
                "newText": "# demo updated",
            }],
        }));
        self.emit_update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": edit_id,
            "status": "completed",
            "rawOutput": { "output": "Applied edit to README.md" },
        }));

        self.emit_update(json!({
            "sessionUpdate": "usage_update",
            "used": 1200,
            "size": 1_048_576,
            "_meta": {
                "antigravity": {
                    "turnUsage": { "inputTokens": 900, "outputTokens": 300 },
                }
            }
        }));

        let msg_id = self.alloc_msg_id();
        self.emit_message_chunk(&msg_id, "Streamed ");
        self.emit_message_chunk(&msg_id, "reply.");
        self.finish_simple_turn(&id, text, "Streamed reply.".to_string(), 900, 300);
    }

    fn run_hook_prompt(
        &mut self,
        id: Value,
        text: String,
        tool: &str,
        arg: &str,
        simulate_exit1: bool,
    ) {
        let raw_input = hook_tool_args(tool, arg);
        match self.evaluate_pre_tool_hooks(tool, &raw_input, simulate_exit1) {
            HookDecision::Deny(reason) => {
                let call_id = self.alloc_call_id("hook");
                self.emit_update(json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": call_id,
                    "name": tool,
                    "status": "in_progress",
                    "rawInput": raw_input,
                }));
                self.emit_update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": "failed",
                    "rawOutput": { "error": reason },
                }));
                let reply = format!("hook-denied: {reason}");
                let msg_id = self.alloc_msg_id();
                self.emit_message_chunk(&msg_id, &reply);
                self.finish_simple_turn(&id, text, reply, 90, 15);
            }
            HookDecision::ForceAsk => {
                self.open_permission_turn(id, text, tool, raw_input, PermKind::HookAsk);
            }
            HookDecision::Allow => {
                if self.mode_requires_permission(tool) {
                    self.open_permission_turn(id, text, tool, raw_input, PermKind::HookAsk);
                } else {
                    let call_id = self.alloc_call_id("hook");
                    self.emit_update(json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": call_id,
                        "name": tool,
                        "status": "in_progress",
                        "rawInput": raw_input,
                    }));
                    self.emit_update(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": "completed",
                        "rawOutput": { "output": "ok" },
                    }));
                    let reply = "hook-allowed".to_string();
                    let msg_id = self.alloc_msg_id();
                    self.emit_message_chunk(&msg_id, &reply);
                    self.finish_simple_turn(&id, text, reply, 90, 15);
                }
            }
        }
    }

    fn run_lead_write_prompt(
        &mut self,
        id: Value,
        text: String,
        path: String,
        simulate_exit1: bool,
    ) {
        let raw_input = hook_tool_args("write_file", &path);
        match self.evaluate_pre_tool_hooks("write_file", &raw_input, simulate_exit1) {
            HookDecision::Deny(reason) => {
                let call_id = self.alloc_call_id("hook");
                self.emit_update(json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": call_id,
                    "name": "write_file",
                    "status": "in_progress",
                    "rawInput": raw_input,
                }));
                self.emit_update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": "failed",
                    "rawOutput": { "error": reason },
                }));
                let reply = format!("same_turn_continued: {reason}");
                let msg_id = self.alloc_msg_id();
                self.emit_message_chunk(&msg_id, &reply);
                self.finish_simple_turn(&id, text, reply, 90, 15);
            }
            HookDecision::ForceAsk => {
                self.open_permission_turn(
                    id,
                    text,
                    "write_file",
                    raw_input,
                    PermKind::LeadWrite { path },
                );
            }
            HookDecision::Allow => {
                if self.mode == "default" {
                    self.open_permission_turn(
                        id,
                        text,
                        "write_file",
                        raw_input,
                        PermKind::LeadWrite { path },
                    );
                } else {
                    let _ = fs::write(&path, "written");
                    let call_id = self.alloc_call_id("hook");
                    self.emit_update(json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": call_id,
                        "name": "write_file",
                        "status": "in_progress",
                        "rawInput": raw_input,
                    }));
                    self.emit_update(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": "completed",
                        "rawOutput": { "output": "ok" },
                    }));
                    let reply = "lead-write-allowed".to_string();
                    let msg_id = self.alloc_msg_id();
                    self.emit_message_chunk(&msg_id, &reply);
                    self.finish_simple_turn(&id, text, reply, 90, 15);
                }
            }
        }
    }

    fn mode_requires_permission(&self, tool: &str) -> bool {
        if self.bypass {
            return false;
        }
        if tool == "call_mcp_tool" || tool.starts_with("mcp__") {
            return true;
        }
        if self.mode == "auto" {
            return false;
        }
        match self.mode.as_str() {
            "accept-edits" => tool == "run_command",
            _ => matches!(
                tool,
                "edit_file"
                    | "write_file"
                    | "write_to_file"
                    | "replace_file_content"
                    | "multi_replace_file_content"
                    | "run_command"
            ),
        }
    }

    fn evaluate_pre_tool_hooks(
        &self,
        tool: &str,
        raw_input: &Value,
        simulate_exit1: bool,
    ) -> HookDecision {
        let payload = json!({
            "hookEventName": "PreToolUse",
            "cwd": self.cwd,
            "toolCall": {
                "name": tool,
                "args": raw_input,
            },
        })
        .to_string();

        let mut force_ask = false;
        for dir in &self.add_dirs {
            let agents_dir = dir.join(".agents");
            let hooks_path = agents_dir.join("hooks.json");
            let Ok(raw) = fs::read_to_string(&hooks_path) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            for command in pre_tool_use_commands(&parsed) {
                let effective = if simulate_exit1 {
                    replace_hook_lhs_with_exit1(&command)
                } else {
                    command
                };
                match invoke_hook_command(&agents_dir, &effective, &payload) {
                    HookDecision::Deny(reason) => return HookDecision::Deny(reason),
                    HookDecision::ForceAsk => force_ask = true,
                    HookDecision::Allow => {}
                }
            }
        }
        if force_ask {
            HookDecision::ForceAsk
        } else {
            HookDecision::Allow
        }
    }

    fn open_permission_turn(
        &mut self,
        prompt_rpc_id: Value,
        prompt_text: String,
        tool: &str,
        raw_input: Value,
        kind: PermKind,
    ) {
        let call_id = self.alloc_call_id("call");
        self.emit_update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "name": tool,
            "status": "in_progress",
            "rawInput": raw_input,
        }));
        let ask_rpc_id = self.alloc_server_rpc_id();
        emit(&json!({
            "jsonrpc": "2.0",
            "id": ask_rpc_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": self.session_id,
                "toolCall": {
                    "toolCallId": call_id,
                    "name": tool,
                    "rawInput": raw_input,
                },
                "options": [
                    { "optionId": "allow_once", "kind": "allow_once", "name": "Allow once" },
                    { "optionId": "reject_once", "kind": "reject_once", "name": "Reject once" },
                ],
            }
        }));
        self.active_turn = Some(ActiveTurn::WaitingPermission {
            prompt_rpc_id,
            ask_rpc_id,
            call_id,
            kind,
            prompt_text,
        });
    }

    fn open_question_turn(&mut self, prompt_rpc_id: Value, prompt_text: String) {
        let call_id = self.alloc_call_id("ask");
        self.emit_update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "name": "ask_question",
            "status": "in_progress",
            "rawInput": { "question": "Which drink do you want?" },
        }));
        let ask_rpc_id = self.alloc_server_rpc_id();
        emit(&json!({
            "jsonrpc": "2.0",
            "id": ask_rpc_id,
            "method": "elicitation/create",
            "params": {
                "elicitationId": "elicit-1",
                "message": "Pick a drink",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": {
                            "type": "string",
                            "title": "Drink",
                            "description": "Which drink do you want?",
                            "oneOf": [
                                { "const": "tea", "title": "Tea", "description": "Hot green tea" },
                                { "const": "coffee", "title": "Coffee", "description": "Fresh espresso" },
                            ]
                        },
                        "q1_other": {
                            "type": "string",
                            "title": "Other drink",
                        }
                    }
                }
            }
        }));
        self.active_turn = Some(ActiveTurn::WaitingQuestion {
            prompt_rpc_id,
            ask_rpc_id,
            call_id,
            prompt_text,
            reply_prefix: "drink=",
        });
    }

    fn open_tagged_question_turn(
        &mut self,
        prompt_rpc_id: Value,
        prompt_text: String,
        tag: &str,
        question: &str,
    ) {
        let tagged = format!("[{tag}] {question}");
        let call_id = self.alloc_call_id("ask");
        self.emit_update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "name": "ask_question",
            "status": "in_progress",
            "rawInput": {
                "questions": [{
                    "question": tagged,
                    "options": ["Yes", "No"],
                    "is_multi_select": false,
                }]
            },
        }));
        let ask_rpc_id = self.alloc_server_rpc_id();
        emit(&json!({
            "jsonrpc": "2.0",
            "id": ask_rpc_id,
            "method": "elicitation/create",
            "params": {
                "elicitationId": format!("elicit-{}", self.next_server_rpc_id),
                "message": tagged,
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": {
                            "type": "string",
                            "title": tagged,
                            "oneOf": [
                                { "const": "Yes", "title": "Yes" },
                                { "const": "No", "title": "No" },
                            ]
                        },
                        "q1_other": {
                            "type": "string",
                            "title": "Other",
                        }
                    }
                }
            }
        }));
        self.active_turn = Some(ActiveTurn::WaitingQuestion {
            prompt_rpc_id,
            ask_rpc_id,
            call_id,
            prompt_text,
            reply_prefix: "answered: ",
        });
    }

    fn start_writing(
        &mut self,
        id: Value,
        text: String,
        mut rest: VecDeque<&'static str>,
        held: bool,
    ) {
        let background = text.contains("E2E_BACKGROUND").then(|| {
            let call_id = self.alloc_call_id("call");
            self.emit_update(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": call_id,
                "name": "run_command",
                "status": "in_progress",
                "rawInput": { "CommandLine": "sleep 7 && echo slept", "WaitMsBeforeAsync": 500 },
            }));
            call_id
        });
        let msg_id = self.alloc_msg_id();
        self.emit_message_chunk(&msg_id, rest.pop_front().unwrap_or_default());
        self.active_turn = Some(ActiveTurn::Writing {
            prompt_rpc_id: id,
            first_text: text,
            msg_id,
            rest,
            steers: Vec::new(),
            held,
            background,
        });
    }

    // WHY: as 1.6.4, a steer ends the old prompt at once, but its message goes on under its own id, and one
    // answer to every steer follows under a new one.
    fn finish_writing(&mut self) {
        let Some(ActiveTurn::Writing {
            prompt_rpc_id,
            first_text,
            msg_id,
            rest,
            steers,
            ..
        }) = self.active_turn.take()
        else {
            return;
        };
        for more in rest {
            self.emit_message_chunk(&msg_id, more);
        }
        self.emit_usage(120, 30);
        self.turns.push((first_text, String::new()));
        if !steers.is_empty() {
            let reply = format!("steered: {}", steers.join("; "));
            let answer_id = self.alloc_msg_id();
            self.emit_update(json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": answer_id,
                "content": { "type": "text", "text": "Now the message." },
            }));
            self.emit_message_chunk(&answer_id, &reply);
            self.turns.push((steers.join("; "), reply));
        }
        self.running.clear();
        self.save_session();
        reply_ok(
            &prompt_rpc_id,
            json!({
                "stopReason": "end_turn",
                "usage": { "inputTokens": 220, "outputTokens": 50 },
            }),
        );
    }

    fn emit_usage(&self, input: u64, output: u64) {
        self.emit_update(json!({
            "sessionUpdate": "usage_update",
            "used": input + output,
            "size": 1_048_576,
            "_meta": {
                "antigravity": { "turnUsage": { "inputTokens": input, "outputTokens": output } }
            }
        }));
    }

    fn finish_released(&mut self) {
        match self.active_turn {
            Some(ActiveTurn::Writing { .. })
                if fs::remove_file(self.control.join("release-writing")).is_ok() =>
            {
                self.finish_writing()
            }
            _ => self.finish_released_command(),
        }
    }

    fn finish_released_command(&mut self) {
        if !matches!(self.active_turn, Some(ActiveTurn::CommandRunning { .. }))
            || fs::remove_file(self.control.join("release-command")).is_err()
        {
            return;
        }
        if let Some(ActiveTurn::CommandRunning {
            prompt_rpc_id,
            call_id,
            prompt_text,
        }) = self.active_turn.take()
        {
            if prompt_text.contains("E2E_LATE_ERROR") {
                self.cut_running();
                reply_err(&prompt_rpc_id, -32603, "model unavailable");
                return;
            }
            self.emit_update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call_id,
                "status": "completed",
                "rawOutput": { "output": "slept", "exit_code": 0 },
            }));
            let reply = format!("command done, answering: {prompt_text}");
            let msg_id = self.alloc_msg_id();
            self.emit_message_chunk(&msg_id, &reply);
            self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 120, 20);
        }
    }

    fn handle_cancel(&mut self) {
        if self
            .running
            .iter()
            .any(|text| text.contains("E2E_LATE_CANCEL"))
        {
            return;
        }
        self.hung = self.running.iter().any(|text| text.contains("E2E_HANG"));
        if self.hung {
            return;
        }
        self.cut_running();
        match self.active_turn.take() {
            Some(
                ActiveTurn::Writing { prompt_rpc_id, .. }
                | ActiveTurn::Refused { prompt_rpc_id, .. },
            ) => {
                self.emit_usage(50, 10);
                reply_ok(
                    &prompt_rpc_id,
                    json!({
                        "stopReason": "cancelled",
                        "usage": { "inputTokens": 50, "outputTokens": 10 },
                    }),
                );
            }
            Some(ActiveTurn::CommandRunning {
                prompt_rpc_id,
                call_id,
                ..
            })
            | Some(ActiveTurn::WaitingPermission {
                prompt_rpc_id,
                call_id,
                ..
            })
            | Some(ActiveTurn::WaitingQuestion {
                prompt_rpc_id,
                call_id,
                ..
            }) => {
                self.emit_update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": "failed",
                    "rawOutput": { "error": "cancelled" },
                }));
                reply_ok(
                    &prompt_rpc_id,
                    json!({
                        "stopReason": "cancelled",
                        "usage": { "inputTokens": 100, "outputTokens": 0 },
                    }),
                );
            }
            None => {}
        }
    }

    fn handle_client_response(&mut self, msg: &Value) {
        let Some(resp_id) = msg.get("id") else {
            return;
        };
        let matches_turn = match &self.active_turn {
            Some(ActiveTurn::WaitingPermission { ask_rpc_id, .. })
            | Some(ActiveTurn::WaitingQuestion { ask_rpc_id, .. }) => ask_rpc_id == resp_id,
            _ => false,
        };
        if !matches_turn {
            return;
        }
        let result = msg.get("result").unwrap_or(&Value::Null);
        match self.active_turn.take() {
            Some(ActiveTurn::WaitingPermission {
                prompt_rpc_id,
                call_id,
                kind,
                prompt_text,
                ..
            }) => {
                let outcome = result
                    .pointer("/outcome/outcome")
                    .and_then(Value::as_str)
                    .unwrap_or("cancelled");
                let option_id = result
                    .pointer("/outcome/optionId")
                    .and_then(Value::as_str)
                    .unwrap_or("cancelled");
                let allowed = outcome == "selected"
                    && !option_id.contains("reject")
                    && !option_id.contains("deny");

                self.emit_update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": if allowed { "completed" } else { "failed" },
                    "rawOutput": if allowed {
                        json!({ "output": "ok" })
                    } else {
                        json!({ "error": "Permission denied" })
                    },
                }));

                match kind {
                    _ if !allowed && prompt_text.contains("E2E_SLOW_RESULT") => {
                        self.active_turn = Some(ActiveTurn::Refused {
                            prompt_rpc_id,
                            prompt_text,
                        });
                    }
                    PermKind::AskDeny if !allowed => {
                        self.turns.push((prompt_text, String::new()));
                        self.running.clear();
                        self.save_session();
                        reply_ok(
                            &prompt_rpc_id,
                            json!({
                                "stopReason": "end_turn",
                                "usage": { "inputTokens": 150, "outputTokens": 20 },
                            }),
                        );
                    }
                    PermKind::AskAllow | PermKind::AskDeny => {
                        let reply = format!("allowed={option_id}");
                        let msg_id = self.alloc_msg_id();
                        self.emit_message_chunk(&msg_id, &reply);
                        self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 200, 40);
                    }
                    PermKind::AskThenSteer => {
                        let reply = format!("ask-then-steer={option_id}");
                        let msg_id = self.alloc_msg_id();
                        self.emit_message_chunk(&msg_id, &reply);
                        self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 170, 30);
                    }
                    PermKind::CancelWithAsk => {
                        let reply = format!("cancel-answered={option_id}");
                        let msg_id = self.alloc_msg_id();
                        self.emit_message_chunk(&msg_id, &reply);
                        self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 100, 10);
                    }
                    PermKind::NamelessThenPush => {
                        let push = hook_tool_args("run_command", "git push");
                        self.open_permission_turn(
                            prompt_rpc_id,
                            prompt_text,
                            "run_command",
                            push,
                            PermKind::HookAsk,
                        );
                    }
                    PermKind::HookAsk => {
                        let reply =
                            format!("ask-result: {}", if allowed { "allow" } else { "deny" });
                        let msg_id = self.alloc_msg_id();
                        self.emit_message_chunk(&msg_id, &reply);
                        self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 80, 15);
                    }
                    PermKind::McpRead => {
                        let reply = format!("mcp-read={option_id}");
                        let msg_id = self.alloc_msg_id();
                        self.emit_message_chunk(&msg_id, &reply);
                        self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 110, 15);
                    }
                    PermKind::LeadWrite { path } => {
                        if allowed {
                            let _ = fs::write(&path, "written");
                            let reply = "lead-write-allowed".to_string();
                            let msg_id = self.alloc_msg_id();
                            self.emit_message_chunk(&msg_id, &reply);
                            self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 90, 15);
                        } else {
                            self.turns.push((prompt_text, String::new()));
                            self.running.clear();
                            self.save_session();
                            reply_ok(
                                &prompt_rpc_id,
                                json!({
                                    "stopReason": "end_turn",
                                    "usage": { "inputTokens": 90, "outputTokens": 15 },
                                }),
                            );
                        }
                    }
                    PermKind::LeadBackstop { write_path } => {
                        if allowed {
                            if let Some(path) = write_path {
                                let _ = fs::write(&path, "written");
                            }
                            let reply = "backstop_allowed".to_string();
                            let msg_id = self.alloc_msg_id();
                            self.emit_message_chunk(&msg_id, &reply);
                            self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 90, 15);
                        } else {
                            self.turns.push((prompt_text, String::new()));
                            self.running.clear();
                            self.save_session();
                            reply_ok(
                                &prompt_rpc_id,
                                json!({
                                    "stopReason": "end_turn",
                                    "usage": { "inputTokens": 90, "outputTokens": 15 },
                                }),
                            );
                        }
                    }
                }
            }
            Some(ActiveTurn::WaitingQuestion {
                prompt_rpc_id,
                call_id,
                prompt_text,
                reply_prefix,
                ..
            }) => {
                let action = result
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("decline");
                let answer = if action == "accept" {
                    result
                        .pointer("/content/q1_other")
                        .and_then(Value::as_str)
                        .or_else(|| result.pointer("/content/q1").and_then(Value::as_str))
                        .unwrap_or("empty")
                } else {
                    action
                };
                self.emit_update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": "completed",
                    "rawOutput": { "answer": answer },
                }));
                let reply = format!("{reply_prefix}{answer}");
                let msg_id = self.alloc_msg_id();
                self.emit_message_chunk(&msg_id, &reply);
                self.finish_simple_turn(&prompt_rpc_id, prompt_text, reply, 160, 25);
            }
            _ => {}
        }
    }

    fn finish_simple_turn(
        &mut self,
        id: &Value,
        prompt: String,
        reply: String,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        self.turns.push((prompt, reply));
        self.running.clear();
        self.save_session();
        reply_ok(
            id,
            json!({
                "stopReason": "end_turn",
                "usage": { "inputTokens": input_tokens, "outputTokens": output_tokens },
            }),
        );
    }

    fn emit_message_chunk(&self, message_id: &str, text: &str) {
        self.emit_update(json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": message_id,
            "content": { "type": "text", "text": text },
        }));
    }

    fn emit_update(&self, update: Value) {
        emit(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": self.session_id,
                "update": update,
            },
        }));
    }

    fn session_descriptor(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)" },
                    { "modelId": "gemini-4-neon-low", "name": "Gemini Neon (Low)" },
                    { "modelId": "gemini-4-carbon-low", "name": "Gemini Carbon (Low)" },
                    { "modelId": "gemini-4-carbon-medium", "name": "Gemini Carbon (Medium)" },
                    { "modelId": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" },
                ]
            },
            "modes": {
                "currentModeId": self.mode,
                "availableModes": [
                    { "id": "default", "name": "Default" },
                    { "id": "accept-edits", "name": "Accept Edits" },
                    { "id": "auto", "name": "Auto" },
                    { "id": "plan", "name": "Plan" },
                ]
            },
            "configOptions": self.config_options(),
        })
    }

    fn config_options(&self) -> Value {
        json!([
            {
                "id": "model",
                "category": "model",
                "currentValue": self.model,
                "options": [
                    { "value": "gemini-4-neon", "name": "Gemini Neon" },
                    { "value": "gemini-4-carbon", "name": "Gemini Carbon" },
                    { "value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" },
                ]
            },
            {
                "id": "thought_level",
                "category": "thought_level",
                "currentValue": self.effort,
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" },
                ]
            },
            {
                "id": "mode",
                "category": "mode",
                "currentValue": self.mode,
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "accept-edits", "name": "Accept Edits" },
                    { "value": "auto", "name": "Auto" },
                    { "value": "plan", "name": "Plan" },
                ]
            }
        ])
    }
}

fn replace_hook_lhs_with_exit1(command: &str) -> String {
    let exe = std::env::current_exe().expect("stub exe");
    let exe = exe.to_string_lossy();
    let fail = if cfg!(windows) {
        format!("\"{}\" --fail-stage-guard", exe.replace('"', "\"\""))
    } else {
        format!("'{}' --fail-stage-guard", exe.replace('\'', "'\\''"))
    };
    match command.split_once(" || ") {
        Some((_, rhs)) => format!("{fail} || {rhs}"),
        None => fail,
    }
}

fn pre_tool_use_commands(hooks_json: &Value) -> Vec<String> {
    let Some(obj) = hooks_json.as_object() else {
        return Vec::new();
    };
    let collect_entries = |val: &Value| -> Vec<String> {
        val.as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("hooks").and_then(Value::as_array))
            .flatten()
            .filter(|h| h.get("type").and_then(Value::as_str) == Some("command"))
            .filter_map(|h| h.get("command").and_then(Value::as_str).map(str::to_string))
            .collect()
    };
    let top = obj
        .get("PreToolUse")
        .map(collect_entries)
        .unwrap_or_default();
    let nested = obj
        .values()
        .filter_map(|group| group.get("PreToolUse"))
        .flat_map(collect_entries);
    top.into_iter().chain(nested).collect()
}

fn invoke_hook_command(agents_dir: &Path, command: &str, payload: &str) -> HookDecision {
    let mut cmd = shell_command(command);
    let child = cmd
        .current_dir(agents_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return HookDecision::Deny(format!("hook spawn failed: {e}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let output = match child.wait_with_output() {
        Ok(out) => out,
        Err(e) => return HookDecision::Deny(format!("hook wait failed: {e}")),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return HookDecision::Deny(format!("hook exited {}: {}", output.status, stderr.trim()));
    }
    let parsed: Value = match serde_json::from_slice(&output.stdout) {
        Ok(val) => val,
        Err(e) => return HookDecision::Deny(format!("invalid hook json: {e}")),
    };
    match parsed.get("decision").and_then(Value::as_str) {
        Some("deny") => HookDecision::Deny(
            parsed
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("denied by hook")
                .to_string(),
        ),
        Some("force_ask") => HookDecision::ForceAsk,
        _ => HookDecision::Allow,
    }
}

#[cfg(unix)]
fn shell_command(command: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    use std::os::windows::process::CommandExt as _;
    let mut cmd = Command::new("cmd");
    cmd.arg("/c").raw_arg(command);
    cmd
}

fn hook_tool_args(tool: &str, arg: &str) -> Value {
    match tool {
        "write_file" => json!({ "Path": arg, "Content": "test" }),
        "edit_file" => json!({ "Path": arg, "Target": "old", "Replacement": "new" }),
        "read_file" => json!({ "Path": arg }),
        "run_command" => json!({ "CommandLine": arg }),
        "notebook_edit" => json!({ "NotebookPath": arg, "NewSource": "test" }),
        "manage_task" => json!({ "Action": "send_input", "TaskId": "1", "Input": arg }),
        "call_mcp_tool" => {
            let (server, name) = arg.split_once('/').unwrap_or(("other", arg));
            json!({ "ServerName": server, "ToolName": name, "Arguments": {} })
        }
        t if t.starts_with("mcp__") => json!({}),
        _ => json!({ "arg": arg }),
    }
}

fn extract_hook_args(prompt: &str, keyword: &str) -> Option<(String, String)> {
    let at = prompt.find(keyword)?;
    let rest = prompt[at + keyword.len()..].lines().next()?.trim();
    let (tool, arg) = rest.split_once(char::is_whitespace)?;
    Some((tool.trim().to_string(), arg.trim().to_string()))
}

fn extract_single_arg(prompt: &str, keyword: &str) -> Option<String> {
    let at = prompt.find(keyword)?;
    let rest = prompt[at + keyword.len()..].lines().next()?.trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

fn is_write_tool(tool: &str) -> bool {
    matches!(
        tool,
        "write_file"
            | "write_to_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "notebook_edit"
            | "edit_notebook"
    )
}

fn prompt_blocks(params: &Value) -> Vec<String> {
    params
        .get("prompt")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

fn is_own_command(text: &str) -> bool {
    text == "/usage" || text == "/compact" || text.starts_with("/compact ")
}

fn extract_mcp_names(params: &Value) -> Vec<String> {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn split_variant(model_id: &str) -> (&str, Option<&str>) {
    for (suffix, effort) in [
        ("-none", "none"),
        ("-low", "low"),
        ("-medium", "medium"),
        ("-high", "high"),
        ("-xhigh", "xhigh"),
        ("-max", "max"),
    ] {
        if let Some(base) = model_id.strip_suffix(suffix)
            && !base.is_empty()
        {
            return (base, Some(effort));
        }
    }
    (model_id, None)
}

fn reply_ok(id: &Value, result: Value) {
    emit(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }));
}

fn reply_err(id: &Value, code: i64, message: &str) {
    emit(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    }));
}

fn emit(value: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
