use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyprlayer_models::agent::{Harness, PermissionMode, Stage};
use hyprlayer_models::session::{ClientRef, ExitOutcome, QuestionAnswers, SessionEvent};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot};

use super::guard::{self, AgyGuardPolicy, AgyPosture};
use super::protocol::{Incoming, RpcError, Translator, TranslatorConfig, decode_line};
use super::stop_note::Debt;
use crate::contract::driver::{
    AgentDriver, AskReply, AskTaken, KillFlag, Message, OpenPrompt, OwedCut, UsageSoFar, echoed_id,
    remote_control_unavailable_detail,
};
use crate::contract::support::ShellCheck;
use crate::error::{CoreError, Result};

const STDERR_RING_LINES: usize = 200;
const EVENT_CHANNEL_CAP: usize = 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(45);

type TitleCallback = Arc<dyn Fn(String) + Send + Sync>;
type PendingReplies =
    Arc<StdMutex<HashMap<u64, oneshot::Sender<std::result::Result<Value, RpcError>>>>>;

pub type LeadAskFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>;
pub type LeadAskEvaluator =
    Arc<dyn Fn(String, Option<Value>, PathBuf) -> LeadAskFuture + Send + Sync>;

pub struct SpawnConfig {
    pub agy_bin: PathBuf,
    pub cwd: PathBuf,
    pub stage: Stage,
    pub permission_mode: PermissionMode,
    pub posture: AgyPosture,
    pub policy: AgyGuardPolicy,
    pub shell_check: Option<ShellCheck>,
    pub agy_settings_paths: Vec<PathBuf>,
    pub prior_thread_tokens: u64,
    pub owed: Debt,
    pub add_dirs: Vec<PathBuf>,
    pub mcp_servers: Vec<Value>,
    pub resume: Option<String>,
    pub owed_cut: Option<OwedCut>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub append_system_prompt: Option<String>,
    pub lead_system_prompt: Option<String>,
    pub lead_ask: Option<LeadAskEvaluator>,
    pub env: Vec<(String, String)>,
    pub launch_dir: Option<PathBuf>,
    pub on_title: Option<TitleCallback>,
    pub created_session_id: Option<Arc<StdMutex<Option<String>>>>,
}

pub struct AgyDriver {
    session_id: String,
    stdin_tx: mpsc::UnboundedSender<String>,
    events: broadcast::Sender<SessionEvent>,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    pending: PendingReplies,
    state: Arc<StdMutex<Translator>>,
    killer: crate::process::TreeKiller,
    rewound: bool,
}

struct Opened {
    session_id: String,
    model: Option<String>,
    rewound: bool,
}

fn build_acp_command(config: &SpawnConfig) -> Command {
    let mut cmd = Command::new(&config.agy_bin);
    crate::process::appimage::scrub_tokio(&mut cmd);
    cmd.arg("acp");
    if config.posture.skips_permissions() {
        cmd.arg("--dangerously-skip-permissions");
    }
    for dir in &config.add_dirs {
        cmd.arg("--add-dir").arg(dir);
    }
    cmd.current_dir(&config.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in &config.env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

impl AgyDriver {
    pub async fn spawn(config: SpawnConfig) -> Result<(Self, broadcast::Receiver<SessionEvent>)> {
        let mut cmd = build_acp_command(&config);

        let mut child = match crate::process::spawn_supervised(&mut cmd) {
            Ok(child) => child,
            Err(e) => {
                if let Some(dir) = &config.launch_dir {
                    remove_launch_dir(dir);
                }
                return Err(if e.kind() == std::io::ErrorKind::NotFound {
                    CoreError::BinaryMissing { name: "agy".into() }
                } else {
                    CoreError::Io(e)
                });
            }
        };

        let killer = child.killer();
        let stdin = child.take_stdin().expect("stdin piped");
        let stdout = child.take_stdout().expect("stdout piped");
        let stderr = child.take_stderr().expect("stderr piped");

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAP);
        let mut primary_rx = events_tx.subscribe();
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel::<String>();
        let stderr_ring = Arc::new(StdMutex::new(Vec::<String>::new()));
        let kill_flag = Arc::new(KillFlag::default());
        let pending = Arc::new(StdMutex::new(HashMap::new()));
        let state = Arc::new(StdMutex::new(Translator::new(TranslatorConfig {
            policy: config.policy.clone(),
            shell_check: config.shell_check,
            agy_settings_paths: config.agy_settings_paths.clone(),
            posture: config.posture,
            permission_mode: config.permission_mode,
            stage: config.stage,
            cwd: config.cwd.clone(),
            model: config.model.clone(),
            effort: config.effort.clone(),
            prior_thread_tokens: config.prior_thread_tokens,
            owed: config.owed,
        })));

        tokio::spawn(write_loop(stdin, stdin_rx));
        tokio::spawn(stderr_loop(stderr, stderr_ring.clone()));
        tokio::spawn(read_and_wait(
            child,
            stdout,
            ReaderContext {
                events: events_tx.clone(),
                stderr_ring: stderr_ring.clone(),
                kill_flag: kill_flag.clone(),
                pending: pending.clone(),
                state: state.clone(),
                stdin_tx: stdin_tx.downgrade(),
                launch_dir: config.launch_dir.clone(),
                on_title: config.on_title.clone(),
                lead_ask: config.lead_ask.clone(),
            },
        ));

        let driver = Self {
            session_id: String::new(),
            stdin_tx,
            events: events_tx,
            stderr_ring,
            kill_flag,
            pending,
            state,
            killer,
            rewound: true,
        };

        let Opened {
            session_id,
            model,
            rewound,
        } = match driver.handshake(&config).await {
            Ok(started) => started,
            Err(e) => {
                driver.kill();
                drop(driver);
                let _ = tokio::time::timeout(Duration::from_secs(3), async {
                    while let Ok(ev) = primary_rx.recv().await {
                        if matches!(ev, SessionEvent::Exited { .. }) {
                            break;
                        }
                    }
                })
                .await;
                return Err(e);
            }
        };

        let driver = Self {
            session_id,
            rewound,
            ..driver
        };

        let mcp_servers = (!config.mcp_servers.is_empty()).then(|| {
            config
                .mcp_servers
                .iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        });
        let _ = driver.events.send(SessionEvent::Init {
            provider_session_id: driver.session_id.clone(),
            model,
            mcp_servers,
        });

        Ok((driver, primary_rx))
    }

    async fn handshake(&self, config: &SpawnConfig) -> Result<Opened> {
        self.request("initialize", initialize_params()).await?;

        // WHY: `session/new` persists `_meta.antigravity.systemPrompt.append` permanently while
        // `session/load` applies it per load without duplicating stale instructions across resumes,
        // compactions, or rewinds.
        let (result, session_id, rewound) = match (&config.resume, &config.lead_system_prompt) {
            (None, Some(lead_prompt)) => self.open_fresh_lead_session(config, lead_prompt).await?,
            _ => self.open_standard_session(config).await?,
        };
        lock(&self.state).session_id = session_id.clone();

        let initial_model = current_config_value(&result, "model")
            .or_else(|| {
                result
                    .pointer("/models/currentModelId")
                    .and_then(Value::as_str)
                    .map(strip_effort_suffix)
                    .map(str::to_string)
            })
            .or_else(|| config.model.clone());
        let active_model = self
            .apply_handshake_options(&session_id, config, initial_model)
            .await?;

        lock(&self.state).initialized = true;
        Ok(Opened {
            session_id,
            model: active_model,
            rewound,
        })
    }

    async fn open_fresh_lead_session(
        &self,
        config: &SpawnConfig,
        lead_prompt: &str,
    ) -> Result<(Value, String, bool)> {
        let created = self
            .request(
                "session/new",
                json!({
                    "cwd": config.cwd.to_string_lossy(),
                    "mcpServers": config.mcp_servers,
                }),
            )
            .await?;
        let session_id = created
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| CoreError::OutputParse {
                program: "antigravity".into(),
                detail: "session/new returned no sessionId".into(),
            })?;
        if let Some(slot) = &config.created_session_id {
            *lock(slot) = Some(session_id.clone());
        }
        let load_id = {
            let mut state = lock(&self.state);
            let id = state.alloc_rpc_id();
            state.init_rpc_id = Some(id);
            state.replay(id);
            id
        };
        let loaded = self
            .request_with_id(
                load_id,
                "session/load",
                json!({
                    "sessionId": session_id,
                    "cwd": config.cwd.to_string_lossy(),
                    "mcpServers": config.mcp_servers,
                    "_meta": system_prompt_meta(lead_prompt),
                }),
            )
            .await?;
        Ok((loaded, session_id, true))
    }

    async fn open_standard_session(&self, config: &SpawnConfig) -> Result<(Value, String, bool)> {
        let (method, params, resuming) = match &config.resume {
            Some(session_id) => {
                let mut params = json!({
                    "sessionId": session_id,
                    "cwd": config.cwd.to_string_lossy(),
                    "mcpServers": config.mcp_servers,
                });
                if let Some(append) = &config.lead_system_prompt {
                    params["_meta"] = system_prompt_meta(append);
                }
                ("session/load", params, true)
            }
            None => {
                let mut params = json!({
                    "cwd": config.cwd.to_string_lossy(),
                    "mcpServers": config.mcp_servers,
                });
                if let Some(append) = &config.append_system_prompt {
                    params["_meta"] = system_prompt_meta(append);
                }
                ("session/new", params, false)
            }
        };
        let init_id = {
            let mut state = lock(&self.state);
            let id = state.alloc_rpc_id();
            state.init_rpc_id = Some(id);
            if resuming {
                state.replay(id);
            }
            id
        };
        let opened = self.request_with_id(init_id, method, params).await?;
        let cut = config.owed_cut.as_ref().filter(|_| resuming);
        let forked = match cut {
            Some(cut) => self.fork_after(config, cut).await,
            None => None,
        };
        let rewound = cut.is_none() || forked.is_some();
        let result = forked.unwrap_or(opened);
        let session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| config.resume.clone())
            .ok_or_else(|| CoreError::OutputParse {
                program: "antigravity".into(),
                detail: format!("{method} returned no sessionId"),
            })?;
        if !resuming && let Some(slot) = &config.created_session_id {
            *lock(slot) = Some(session_id.clone());
        }
        Ok((result, session_id, rewound))
    }

    async fn apply_handshake_options(
        &self,
        session_id: &str,
        config: &SpawnConfig,
        initial_model: Option<String>,
    ) -> Result<Option<String>> {
        if !config.posture.skips_permissions() {
            self.request(
                "session/set_mode",
                json!({
                    "sessionId": session_id,
                    "modeId": config.posture.acp_mode,
                }),
            )
            .await?;
        }

        let active_model = match config.model.as_deref().filter(|m| !m.is_empty()) {
            Some(model) => {
                let is_variant = lock(&self.state).is_variant_model(model);
                let applied = if is_variant {
                    self.request(
                        "session/set_model",
                        json!({ "sessionId": session_id, "modelId": model }),
                    )
                    .await
                } else {
                    self.request(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": "model",
                            "value": model,
                        }),
                    )
                    .await
                };
                match applied {
                    Ok(_) => Some(strip_effort_suffix(model).to_string()),
                    Err(e) => {
                        tracing::warn!(
                            "antigravity session {session_id}: could not apply model {model}: {e}"
                        );
                        initial_model
                    }
                }
            }
            None => initial_model,
        };

        if let Some(effort) = config.effort.as_deref().filter(|e| !e.is_empty())
            && let Err(e) = self
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": "thought_level",
                        "value": effort,
                    }),
                )
                .await
        {
            tracing::warn!(
                "antigravity session {session_id}: could not apply effort {effort}: {e}"
            );
        }

        Ok(active_model)
    }

    // WHY: agy forks the whole conversation when it doesn't know the message id, so the fork is counted.
    async fn fork_after(&self, config: &SpawnConfig, cut: &OwedCut) -> Option<Value> {
        let after = {
            let state = lock(&self.state);
            if !cut.held_messages(state.replayed.len()) {
                tracing::info!(
                    "antigravity holds {} turns, not as the chat had: {:?}; it keeps them",
                    state.replayed.len(),
                    cut.held
                );
                return None;
            }
            let last = cut.kept.checked_sub(1)?;
            state.replayed.get(last)?.last_message.clone()?
        };
        let params = |session_id: &str| {
            json!({
                "sessionId": session_id,
                "cwd": config.cwd.to_string_lossy(),
                "mcpServers": config.mcp_servers,
            })
        };
        let mut fork = params(config.resume.as_deref()?);
        fork["_meta"] = json!({ "jetbrains": { "air": { "fork": { "messageId": after } } } });
        let forked = self
            .request("session/fork", fork)
            .await
            .inspect_err(|e| tracing::warn!("antigravity could not fork after {after}: {e}"))
            .ok()?;
        let session_id = forked.get("sessionId").and_then(Value::as_str)?;
        let id = {
            let mut state = lock(&self.state);
            let id = state.alloc_rpc_id();
            state.replay(id);
            id
        };
        let mut load = params(session_id);
        if let Some(append) = &config.lead_system_prompt {
            load["_meta"] = system_prompt_meta(append);
        }
        let mut loaded = self.request_with_id(id, "session/load", load).await.ok()?;
        loaded["sessionId"] = json!(session_id);
        (lock(&self.state).replayed.len() == cut.kept).then_some(loaded)
    }

    pub(crate) fn rewound(&self) -> bool {
        self.rewound
    }

    pub fn provider_session_id(&self) -> &str {
        &self.session_id
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.events.subscribe()
    }

    pub fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
        from_person: bool,
    ) -> Result<()> {
        let echo = SessionEvent::UserMessage {
            text: text.to_string(),
            stage: stage.map(str::to_string),
            prompt_name: prompt_name.map(str::to_string),
            client_message_id: client_message_id.map(str::to_string),
            author: None,
            attachments: Vec::new(),
        };
        let mut state = lock(&self.state);
        let stdin_open = !self.stdin_tx.is_closed();
        let out = state
            .enqueue_user_turn(text.to_string(), echo, from_person, stdin_open)
            .map_err(|reason| match reason {
                "ended" => CoreError::SessionNotFound {
                    session_id: self.session_id.clone(),
                },
                _ => stdin_closed(),
            })?;
        for reply in out.replies {
            if let Err(e) = self.write(reply) {
                state.take_back_last_prompt();
                return Err(e);
            }
        }
        for event in out.events {
            let _ = self.events.send(event);
        }
        Ok(())
    }

    pub fn set_model(&self, model: Option<String>) {
        let mut state = lock(&self.state);
        state.model = model.clone();
        if state.ended || self.stdin_tx.is_closed() {
            return;
        }
        let Some(model) = model.filter(|m| !m.is_empty()) else {
            return;
        };
        if state.is_variant_model(&model) {
            let id = state.alloc_rpc_id();
            let _ = self.write(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_model",
                "params": {
                    "sessionId": self.session_id,
                    "modelId": model,
                },
            }));
        } else {
            let id = state.alloc_rpc_id();
            let _ = self.write(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_config_option",
                "params": {
                    "sessionId": self.session_id,
                    "configId": "model",
                    "value": model,
                },
            }));
            if let Some(effort) = state.effort.clone().filter(|e| !e.is_empty()) {
                let effort_id = state.alloc_rpc_id();
                let _ = self.write(json!({
                    "jsonrpc": "2.0",
                    "id": effort_id,
                    "method": "session/set_config_option",
                    "params": {
                        "sessionId": self.session_id,
                        "configId": "thought_level",
                        "value": effort,
                    },
                }));
            }
        }
    }

    pub fn set_effort(&self, effort: Option<String>) {
        let mut state = lock(&self.state);
        state.effort = effort.clone();
        if state.ended || self.stdin_tx.is_closed() {
            return;
        }
        let Some(effort) = effort.filter(|e| !e.is_empty()) else {
            return;
        };
        let id = state.alloc_rpc_id();
        let _ = self.write(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/set_config_option",
            "params": {
                "sessionId": self.session_id,
                "configId": "thought_level",
                "value": effort,
            },
        }));
    }

    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        let mut state = lock(&self.state);
        if state.ended {
            return Err(CoreError::SessionNotFound {
                session_id: self.session_id.clone(),
            });
        }
        let next = if state.posture.is_lead() {
            AgyPosture::for_lead(mode)
        } else {
            AgyPosture::for_stage(state.stage, mode)
                .with_tool_guard(state.policy.has_tool_restrictions())
        };
        if state.posture.needs_relaunch(next) {
            return Err(CoreError::OutputParse {
                program: "antigravity".into(),
                detail: "changing this permission mode requires restarting Antigravity".into(),
            });
        }
        if self.stdin_tx.is_closed() {
            return Err(stdin_closed());
        }
        let id = state.alloc_rpc_id();
        self.write(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/set_mode",
            "params": {
                "sessionId": self.session_id,
                "modeId": next.acp_mode,
            },
        }))?;
        state.pending_mode_changes.insert(id, (next, mode));
        state.posture = next;
        state.requested_mode = mode;
        Ok(())
    }

    pub fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        let mut state = lock(&self.state);
        let stdin_open = !self.stdin_tx.is_closed();
        let Some(out) = state.respond_permission(request_id, allow, message, None, stdin_open)
        else {
            return Ok(());
        };
        for event in out.events {
            let _ = self.events.send(event);
        }
        for reply in out.replies {
            self.write(reply)?;
        }
        Ok(())
    }

    pub fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        let mut state = lock(&self.state);
        let stdin_open = !self.stdin_tx.is_closed();
        let Some(out) = state.answer_question(request_id, &answers, None, stdin_open) else {
            return Ok(());
        };
        for event in out.events {
            let _ = self.events.send(event);
        }
        for reply in out.replies {
            self.write(reply)?;
        }
        Ok(())
    }

    pub fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        let mut state = lock(&self.state);
        let stdin_open = !self.stdin_tx.is_closed();
        let (taken, out) = state.reply_as(request_id, reply, by, stdin_open);
        for event in out.events {
            let _ = self.events.send(event);
        }
        for line in out.replies {
            self.write(line)?;
        }
        Ok(taken)
    }

    pub fn pending_requests(&self) -> Vec<String> {
        lock(&self.state).pending_request_ids()
    }

    pub fn question_source(&self, request_id: &str) -> Option<String> {
        lock(&self.state).question_source(request_id)
    }

    pub fn interrupt(&self) -> Result<()> {
        let mut state = lock(&self.state);
        let out = state.on_interrupt();
        for event in out.events {
            let _ = self.events.send(event);
        }
        for reply in out.replies {
            self.write(reply)?;
        }
        Ok(())
    }

    pub fn waiting(&self) -> Vec<String> {
        (lock(&self.state).held_back.iter())
            .filter_map(|queued| queued.echo.as_ref().and_then(echoed_id))
            .collect()
    }

    pub fn open_prompts(&self) -> Vec<OpenPrompt> {
        lock(&self.state).open_prompts()
    }

    pub fn decline_unread(&self) -> Vec<SessionEvent> {
        lock(&self.state).decline_unread()
    }

    pub fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar {
            cost_usd: None,
            thread_tokens: lock(&self.state).total_thread_tokens(),
        }
    }

    pub fn kill(&self) {
        self.kill_flag.mark_killed();
        self.killer.kill();
    }

    pub fn kill_detached(&self) {
        self.kill_flag.mark_detached();
        self.killer.kill();
    }

    pub fn pid(&self) -> Option<u32> {
        self.killer.pid
    }

    fn stderr_tail(&self) -> String {
        self.stderr_ring
            .lock()
            .map(|r| r.join("\n"))
            .unwrap_or_default()
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = lock(&self.state).alloc_rpc_id();
        self.request_with_id(id, method, params).await
    }

    async fn request_with_id(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, tx);
        }
        if let Err(e) = self.write(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(e);
        }
        let failed = |detail: String| CoreError::OutputParse {
            program: "antigravity".into(),
            detail,
        };
        match tokio::time::timeout(STARTUP_TIMEOUT, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(err))) => Err(failed(format!("{method}: {}", err.message))),
            Ok(Err(_)) => {
                let tail = self.stderr_tail();
                Err(failed(if tail.is_empty() {
                    format!("{method}: antigravity acp exited")
                } else {
                    format!("{method}: antigravity acp exited: {tail}")
                }))
            }
            Err(_) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err(failed(format!("{method}: timed out")))
            }
        }
    }

    fn write(&self, value: Value) -> Result<()> {
        let mut line = value.to_string();
        line.push('\n');
        self.stdin_tx.send(line).map_err(|_| stdin_closed())
    }
}

fn system_prompt_meta(append: &str) -> Value {
    json!({
        "antigravity": {
            "systemPrompt": { "append": append }
        }
    })
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
            "elicitation": { "form": {} },
        },
        "clientInfo": {
            "name": "hyprlayer",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

fn strip_effort_suffix(model: &str) -> &str {
    ["-none", "-low", "-medium", "-high", "-xhigh", "-max"]
        .iter()
        .find_map(|suffix| model.strip_suffix(suffix).filter(|base| !base.is_empty()))
        .unwrap_or(model)
}

fn current_config_value(result: &Value, config_id: &str) -> Option<String> {
    result
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|opt| opt.get("id").and_then(Value::as_str) == Some(config_id))
        .and_then(|opt| opt.get("currentValue").and_then(Value::as_str))
        .filter(|val| !val.is_empty())
        .map(str::to_string)
}

fn stdin_closed() -> CoreError {
    CoreError::OutputParse {
        program: "antigravity".into(),
        detail: "session stdin is closed".into(),
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn remove_launch_dir(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("could not remove {}: {e}", dir.display());
    }
}

async fn write_loop(
    mut stdin: tokio::process::ChildStdin,
    mut rx: mpsc::UnboundedReceiver<String>,
) {
    while let Some(line) = rx.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
}

async fn stderr_loop(stderr: tokio::process::ChildStderr, ring: Arc<StdMutex<Vec<String>>>) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(mut ring) = ring.lock() {
            ring.push(line);
            let overflow = ring.len().saturating_sub(STDERR_RING_LINES);
            if overflow > 0 {
                ring.drain(0..overflow);
            }
        }
    }
}

struct ReaderContext {
    events: broadcast::Sender<SessionEvent>,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    pending: PendingReplies,
    state: Arc<StdMutex<Translator>>,
    stdin_tx: mpsc::WeakUnboundedSender<String>,
    launch_dir: Option<PathBuf>,
    on_title: Option<TitleCallback>,
    lead_ask: Option<LeadAskEvaluator>,
}

async fn read_and_wait(
    mut child: crate::process::SupervisedChild,
    stdout: tokio::process::ChildStdout,
    ctx: ReaderContext,
) {
    let mut lines = BufReader::new(stdout).lines();

    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let Some(incoming) = decode_line(&line) else {
                    if !line.trim().is_empty() {
                        tracing::debug!(
                            "antigravity sent a line that is not JSON-RPC ({} bytes)",
                            line.len()
                        );
                        let _ = ctx.events.send(SessionEvent::ProtocolError {
                            detail: "antigravity sent output the app could not read".into(),
                            raw: line.chars().take(2000).collect(),
                        });
                    }
                    continue;
                };
                route_incoming(incoming, &ctx);
            }
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("reading antigravity output failed: {e}");
                break;
            }
        }
    }

    {
        let mut s = lock(&ctx.state);
        for declined in s.on_eof() {
            let _ = ctx.events.send(declined);
        }
    }

    if let Ok(mut map) = ctx.pending.lock() {
        for (_, tx) in map.drain() {
            let _ = tx.send(Err(RpcError {
                code: -1,
                message: "antigravity acp exited".into(),
            }));
        }
    }

    let status = child.wait().await;
    if let Some(dir) = &ctx.launch_dir {
        remove_launch_dir(dir);
    }
    let code = status.as_ref().ok().and_then(|s| s.code());
    let stderr_tail = ctx
        .stderr_ring
        .lock()
        .map(|r| r.join("\n"))
        .unwrap_or_default();

    let outcome = ctx.kill_flag.outcome().unwrap_or_else(|| match &status {
        Ok(s) if s.success() => ExitOutcome::Completed,
        Ok(s) => crate::process::exit::outcome_from_status(s),
        Err(_) => ExitOutcome::SpawnFailed,
    });

    let _ = ctx.events.send(SessionEvent::Exited {
        outcome,
        code,
        stderr_tail,
    });
}

fn route_incoming(incoming: Incoming, ctx: &ReaderContext) {
    match incoming {
        Incoming::Response { id, result } => {
            let handled_as_prompt = {
                let mut s = lock(&ctx.state);
                if s.is_active_prompt(id) {
                    let out = if ctx.kill_flag.outcome().is_some() {
                        s.on_prompt_response_killed(id, result.clone())
                    } else {
                        s.on_prompt_response(id, result.clone(), stdin_open(&ctx.stdin_tx))
                    };
                    write_lines(&ctx.stdin_tx, out.replies);
                    send_events(&ctx.events, out.events);
                    true
                } else {
                    let out = s.observe_response(id, &result);
                    write_lines(&ctx.stdin_tx, out.replies);
                    send_events(&ctx.events, out.events);
                    false
                }
            };
            if !handled_as_prompt {
                let waiter = ctx.pending.lock().ok().and_then(|mut map| map.remove(&id));
                match waiter {
                    Some(tx) => {
                        let _ = tx.send(result);
                    }
                    None => {
                        if let Err(err) = result {
                            tracing::debug!(
                                "antigravity rpc {id} failed ({}): {}",
                                err.code,
                                err.message
                            );
                        }
                    }
                }
            }
        }
        Incoming::Notification { method, params } => {
            let title = {
                let mut s = lock(&ctx.state);
                let out = s.on_notification(&method, &params, stdin_open(&ctx.stdin_tx));
                write_lines(&ctx.stdin_tx, out.replies);
                send_events(&ctx.events, out.events);
                out.title
            };
            if let (Some(cb), Some(title)) = (ctx.on_title.as_ref(), title) {
                cb(title);
            }
        }
        Incoming::ServerRequest { id, method, params } => {
            if method == "session/request_permission"
                && let Some(eval) = &ctx.lead_ask
            {
                spawn_lead_permission_eval(id, method, params, eval, ctx);
                return;
            }
            let mut s = lock(&ctx.state);
            let out = s.on_server_request_with_lead_refusal(
                &id,
                &method,
                &params,
                None,
                stdin_open(&ctx.stdin_tx),
            );
            write_lines(&ctx.stdin_tx, out.replies);
            send_events(&ctx.events, out.events);
        }
    }
}

fn spawn_lead_permission_eval(
    id: Value,
    method: String,
    params: Value,
    eval: &LeadAskEvaluator,
    ctx: &ReaderContext,
) {
    let (raw_name, raw_input, cwd, turn_rpc_id) = {
        let mut s = lock(&ctx.state);
        let (raw_name, raw_input, cwd) = s.extract_permission_call(&params);
        let turn_rpc_id = s.active_prompts.front().map(|slot| slot.rpc_id);
        (raw_name, raw_input, cwd, turn_rpc_id)
    };
    let state = Arc::clone(&ctx.state);
    let events = ctx.events.clone();
    let stdin_tx = ctx.stdin_tx.clone();
    let eval = Arc::clone(eval);
    tokio::spawn(async move {
        let lead_refusal = match tokio::time::timeout(
            Duration::from_secs(guard::LEAD_GUARD_WATCHDOG_SECS),
            eval(raw_name, raw_input, cwd),
        )
        .await
        {
            Ok(refusal) => refusal,
            Err(_) => Some(guard::LEAD_GUARD_TIMEOUT_REASON.to_string()),
        };
        let mut s = lock(&state);
        if s.ended || !stdin_open(&stdin_tx) {
            return;
        }
        if let Some(pid) = turn_rpc_id
            && !s
                .active_prompts
                .iter()
                .any(|slot| slot.rpc_id == pid && !slot.stopped)
        {
            return;
        }
        let out = s.on_server_request_with_lead_refusal(
            &id,
            &method,
            &params,
            lead_refusal,
            stdin_open(&stdin_tx),
        );
        write_lines(&stdin_tx, out.replies);
        send_events(&events, out.events);
    });
}

fn stdin_open(stdin_tx: &mpsc::WeakUnboundedSender<String>) -> bool {
    stdin_tx.upgrade().is_some_and(|tx| !tx.is_closed())
}

fn write_lines(stdin_tx: &mpsc::WeakUnboundedSender<String>, lines: Vec<Value>) {
    let Some(tx) = stdin_tx.upgrade() else {
        return;
    };
    for value in lines {
        let _ = tx.send(format!("{value}\n"));
    }
}

fn send_events(events: &broadcast::Sender<SessionEvent>, out: Vec<SessionEvent>) {
    for event in out {
        let _ = events.send(event);
    }
}

impl AgentDriver for AgyDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send_user_turn(text, stage, prompt_name, client_message_id, false)
    }
    fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        let Message {
            text,
            prompt_name,
            client_message_id,
        } = message;
        self.send_user_turn(text, None, prompt_name, client_message_id, true)
    }
    // WHY: no send now for agy yet; its mid-turn prompt joins the running turn.
    fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_next_step(message)
    }
    fn send_waiting_now(&self) -> Result<()> {
        Ok(())
    }
    fn set_model(&self, model: Option<String>) {
        self.set_model(model)
    }
    fn set_effort(&self, effort: Option<String>) {
        self.set_effort(effort)
    }
    fn set_permission_mode<'a>(
        &'a self,
        mode: PermissionMode,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(std::future::ready(self.set_permission_mode(mode)))
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.respond_permission(request_id, allow, message)
    }
    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        self.answer_question(request_id, answers)
    }
    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        self.reply_as(request_id, reply, by)
    }
    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(self.pending_requests())
    }
    fn question_source(&self, request_id: &str) -> Option<String> {
        self.question_source(request_id)
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn open_prompts(&self) -> Vec<OpenPrompt> {
        self.open_prompts()
    }
    fn decline_unread(&self) -> Vec<SessionEvent> {
        self.decline_unread()
    }
    fn set_remote_control<'a>(
        &'a self,
        _enabled: bool,
        _name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async {
            Err(CoreError::OutputParse {
                program: Harness::Antigravity.as_str().into(),
                detail: remote_control_unavailable_detail(Harness::Antigravity),
            })
        })
    }
    fn kill(&self) {
        self.kill()
    }
    fn kill_detached(&self) {
        self.kill_detached()
    }
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
}
