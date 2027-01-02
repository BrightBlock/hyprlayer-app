use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use hyprlayer_models::agent::{PermissionMode, Stage};
use hyprlayer_models::session::{
    ClientRef, Question, QuestionAnswers, QuestionOption, QuestionSubject, SessionEvent,
};
use serde_json::{Map, Value, json};

use super::guard::{self, AgyGuardPolicy, AgyPosture, AskAction, ShellCheck};
use super::stop_note::{Debt, STOP_NOTE, is_own_command};
use crate::agent::{AskReply, AskTaken, OpenPrompt, declined_message};

const EFFORT_SUFFIXES: &[&str] = &["-none", "-low", "-medium", "-high", "-xhigh", "-max"];
const MAX_ASK_RESENDS: u8 = 2;
// WHY: nobody watches in bypass, so an agent that keeps trying a refused call must still end its turn.
const MAX_DENIALS_TOLD: u8 = 5;

const AUTH_ERROR_MARKERS: &[&str] = &[
    "please sign in",
    "not signed in",
    "authentication required",
    "login required",
    "agy login",
    "unauthorized",
    "unauthenticated",
    "invalid credentials",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        result: std::result::Result<Value, RpcError>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

pub fn decode_line(line: &str) -> Option<Incoming> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let obj = v.as_object()?;
    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").filter(|id| !id.is_null());

    match (method, id) {
        (Some(m), Some(id)) => Some(Incoming::ServerRequest {
            id: id.clone(),
            method: m.to_string(),
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (Some(m), None) => Some(Incoming::Notification {
            method: m.to_string(),
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(id)) => {
            let id = id.as_u64()?;
            let result = match obj.get("error") {
                Some(e) => Err(RpcError {
                    code: e.get("code").and_then(Value::as_i64).unwrap_or(-1),
                    message: e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("antigravity request failed")
                        .to_string(),
                }),
                None => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
            };
            Some(Incoming::Response { id, result })
        }
        (None, None) => None,
    }
}

#[derive(Debug, Clone)]
pub struct PromptSlot {
    pub rpc_id: u64,
    pub text: String,
    pub echo: Option<SessionEvent>,
    pub echoed: bool,
    pub ask_resends: u8,
    pub from_person: bool,
    pub stopped: bool,
    stop_covered: bool,
    carries: Debt,
    note_unread: bool,
    acknowledged: bool,
}

#[derive(Debug)]
struct OwedEchoes {
    message_id: String,
    echoes: Vec<SessionEvent>,
}

#[derive(Debug, Clone)]
pub struct QueuedPrompt {
    pub text: String,
    pub echo: Option<SessionEvent>,
    pub from_person: bool,
}

#[derive(Debug, Clone)]
pub struct PendingPermission {
    pub rpc_id: Value,
    pub allow_option_id: String,
    pub deny_option_id: String,
}

#[derive(Debug, Clone)]
pub struct PendingQuestionField {
    pub key: String,
    pub question_text: String,
    pub multi_select: bool,
    pub options: Vec<(String, String)>,
    pub other_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PendingQuestion {
    pub rpc_id: Value,
    pub fields: Vec<PendingQuestionField>,
    pub source: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct CachedToolCall {
    raw_name: Option<String>,
    title: Option<String>,
    raw_input: Option<Value>,
    content: Option<Value>,
}

#[derive(Debug, Default)]
pub struct TranslatorOut {
    pub events: Vec<SessionEvent>,
    pub replies: Vec<Value>,
    pub title: Option<String>,
}

pub struct TranslatorConfig {
    pub policy: AgyGuardPolicy,
    pub shell_check: Option<ShellCheck>,
    pub agy_settings_paths: Vec<PathBuf>,
    pub posture: AgyPosture,
    pub permission_mode: PermissionMode,
    pub stage: Stage,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prior_thread_tokens: u64,
    pub owed: Debt,
}

#[derive(Debug, Default)]
pub struct ReplayedTurn {
    pub last_message: Option<String>,
}

pub struct Translator {
    pub session_id: String,
    next_rpc_id: u64,
    pub load_rpc_id: Option<u64>,
    pub init_rpc_id: Option<u64>,
    pub initialized: bool,
    pub active_prompts: VecDeque<PromptSlot>,
    pub held_back: VecDeque<QueuedPrompt>,
    pub pending_permissions: HashMap<String, PendingPermission>,
    pub pending_questions: HashMap<String, PendingQuestion>,
    pub pending_mode_changes: HashMap<u64, (AgyPosture, PermissionMode)>,
    pub pending_deny_reasons: VecDeque<String>,
    denials_told: u8,
    pub ended: bool,
    pub replaying: bool,
    pub replayed: Vec<ReplayedTurn>,
    replayed_reply: bool,
    suppressed_tool_calls: HashSet<String>,
    emitted_tool_calls: HashSet<String>,
    completed_tool_calls: HashSet<String>,
    cached_tool_calls: HashMap<String, CachedToolCall>,
    thought_buf: String,
    message_buf: String,
    current_message_id: Option<String>,
    owed_echoes: Option<OwedEchoes>,
    last_context_used: Option<u32>,
    completed_thread_tokens: u64,
    current_turn_tokens: u64,
    pub available_variant_ids: HashSet<String>,
    pub available_base_models: HashSet<String>,
    pub policy: AgyGuardPolicy,
    pub shell_check: Option<ShellCheck>,
    agy_settings_paths: Vec<PathBuf>,
    pub posture: AgyPosture,
    pub confirmed_posture: AgyPosture,
    pub requested_mode: PermissionMode,
    pub confirmed_mode: PermissionMode,
    pub stage: Stage,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    owed: Debt,
}

impl Translator {
    pub fn new(config: TranslatorConfig) -> Self {
        Self {
            session_id: String::new(),
            next_rpc_id: 1,
            load_rpc_id: None,
            init_rpc_id: None,
            initialized: false,
            active_prompts: VecDeque::new(),
            held_back: VecDeque::new(),
            pending_permissions: HashMap::new(),
            pending_questions: HashMap::new(),
            pending_mode_changes: HashMap::new(),
            pending_deny_reasons: VecDeque::new(),
            denials_told: 0,
            ended: false,
            replaying: false,
            replayed: Vec::new(),
            replayed_reply: true,
            suppressed_tool_calls: HashSet::new(),
            emitted_tool_calls: HashSet::new(),
            completed_tool_calls: HashSet::new(),
            cached_tool_calls: HashMap::new(),
            thought_buf: String::new(),
            message_buf: String::new(),
            current_message_id: None,
            owed_echoes: None,
            last_context_used: None,
            completed_thread_tokens: config.prior_thread_tokens,
            current_turn_tokens: 0,
            available_variant_ids: HashSet::new(),
            available_base_models: HashSet::new(),
            policy: config.policy,
            shell_check: config.shell_check,
            agy_settings_paths: config.agy_settings_paths,
            posture: config.posture,
            confirmed_posture: config.posture,
            requested_mode: config.permission_mode,
            confirmed_mode: config.permission_mode,
            stage: config.stage,
            cwd: config.cwd,
            model: config.model,
            effort: config.effort,
            owed: config.owed,
        }
    }

    pub fn alloc_rpc_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    pub fn has_pending_asks(&self) -> bool {
        !self.pending_permissions.is_empty() || !self.pending_questions.is_empty()
    }

    pub fn pending_request_ids(&self) -> Vec<String> {
        self.pending_permissions
            .keys()
            .chain(self.pending_questions.keys())
            .cloned()
            .collect()
    }

    pub fn question_source(&self, request_id: &str) -> Option<String> {
        self.pending_questions
            .get(request_id)
            .and_then(|pending| pending.source.clone())
    }

    pub fn extract_permission_call(&mut self, params: &Value) -> (String, Option<Value>, PathBuf) {
        let (_, merged) = self.resolve_permission_tool_call(params);
        (
            merged.raw_name.unwrap_or_default(),
            merged.raw_input,
            self.cwd.clone(),
        )
    }

    pub fn total_thread_tokens(&self) -> Option<u32> {
        let total = self
            .completed_thread_tokens
            .saturating_add(self.current_turn_tokens);
        (total > 0).then(|| total.min(u32::MAX as u64) as u32)
    }

    pub fn is_variant_model(&self, model: &str) -> bool {
        self.available_variant_ids.contains(model)
            || (!self.available_base_models.contains(model) && has_effort_suffix(model))
    }

    pub fn is_active_prompt(&self, rpc_id: u64) -> bool {
        self.active_prompts.iter().any(|slot| slot.rpc_id == rpc_id)
    }

    pub fn has_stopped_prompt(&self) -> bool {
        self.active_prompts.iter().any(|slot| slot.stopped)
    }

    pub fn observe_response(
        &mut self,
        rpc_id: u64,
        result: &std::result::Result<Value, RpcError>,
    ) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        if self.load_rpc_id == Some(rpc_id) {
            self.load_rpc_id = None;
            self.replaying = false;
        }
        let is_init = self.init_rpc_id == Some(rpc_id);
        if is_init {
            self.init_rpc_id = None;
        }
        if let Some((target_posture, target_mode)) = self.pending_mode_changes.remove(&rpc_id) {
            match result {
                Ok(_) => {
                    self.confirmed_posture = target_posture;
                    self.confirmed_mode = target_mode;
                }
                Err(err) => {
                    if self.pending_mode_changes.is_empty() {
                        self.posture = self.confirmed_posture;
                        self.requested_mode = self.confirmed_mode;
                        out.events.push(SessionEvent::PermissionModeChanged {
                            mode: self.confirmed_mode,
                        });
                    }
                    out.events.push(SessionEvent::ProtocolError {
                        detail: format!(
                            "Antigravity refused permission mode change: {}",
                            err.message
                        ),
                        raw: err.message.clone(),
                    });
                }
            }
        }
        if let Ok(val) = result {
            if is_init {
                self.record_available_variants(val);
            }
            self.refresh_config_options(val.get("configOptions"));
        }
        out
    }

    pub fn enqueue_user_turn(
        &mut self,
        text: String,
        echo: SessionEvent,
        from_person: bool,
        stdin_open: bool,
    ) -> std::result::Result<TranslatorOut, &'static str> {
        let mut out = TranslatorOut::default();
        if self.ended {
            return Err("ended");
        }
        if !self.can_send_prompt() || !self.held_back.is_empty() {
            self.held_back.push_back(QueuedPrompt {
                text,
                echo: Some(echo),
                from_person,
            });
            return Ok(out);
        }
        if !stdin_open {
            return Err("closed");
        }
        let text = match self.pending_deny_reasons.pop_front() {
            Some(told) => format!("{told}\n\n{text}"),
            None => text,
        };
        let idle = self.active_prompts.is_empty();
        if idle {
            out.events.push(echo.clone());
        }
        let prompt = QueuedPrompt {
            text,
            echo: Some(echo),
            from_person,
        };
        self.send_prompt(prompt, idle, 0, &mut out);
        Ok(out)
    }

    pub fn take_back_last_prompt(&mut self) {
        if let Some(slot) = self.active_prompts.pop_back() {
            self.settle_debt(&slot, "failed");
        }
    }

    fn send_prompt(
        &mut self,
        prompt: QueuedPrompt,
        echoed: bool,
        ask_resends: u8,
        out: &mut TranslatorOut,
    ) {
        let QueuedPrompt {
            text,
            echo,
            from_person,
        } = prompt;
        if echo.is_some() {
            self.denials_told = 0;
        }
        let carries = if is_own_command(&text) {
            Debt::None
        } else {
            self.take_debt()
        };
        let note = carries.notes(from_person).then_some(STOP_NOTE);
        let rpc_id = self.alloc_rpc_id();
        out.replies
            .push(prompt_request(&self.session_id, rpc_id, note, &text));
        self.active_prompts.push_back(PromptSlot {
            rpc_id,
            text,
            echo,
            echoed,
            ask_resends,
            from_person,
            stopped: false,
            stop_covered: false,
            carries,
            note_unread: note.is_some(),
            acknowledged: false,
        });
    }

    fn take_debt(&mut self) -> Debt {
        let owed = std::mem::take(&mut self.owed);
        let mut stopping = self
            .active_prompts
            .iter_mut()
            .filter(|slot| slot.stopped && !slot.stop_covered)
            .peekable();
        if stopping.peek().is_none() {
            return owed;
        }
        stopping.for_each(|slot| slot.stop_covered = true);
        Debt::Stopped
    }

    fn settle_debt(&mut self, slot: &PromptSlot, turn_status: &str) {
        let owed = match turn_status {
            "completed" => Debt::None,
            "cancelled" if slot.stop_covered => Debt::None,
            "cancelled" => Debt::Stopped,
            _ => slot.carries,
        };
        self.owed = self.owed.max(owed);
    }

    fn has_unread_note(&self) -> bool {
        self.active_prompts.iter().any(|slot| slot.note_unread)
    }

    fn can_send_prompt(&self) -> bool {
        !self.has_pending_asks()
            && !self.has_unread_note()
            && (self.active_prompts.is_empty()
                || (self.active_prompts.len() == 1
                    && self
                        .active_prompts
                        .front()
                        .is_some_and(|head| head.acknowledged || head.stopped)))
    }

    // WHY: agy handles `session/prompt` concurrently, so the next prompt waits until agy starts
    // working on the head prompt (which also ensures any carried stop note has been accepted).
    fn mark_head_acknowledged(&mut self, stdin_open: bool, out: &mut TranslatorOut) {
        if let Some(head) = self
            .active_prompts
            .front_mut()
            .filter(|h| !h.acknowledged || h.note_unread)
        {
            head.acknowledged = true;
            head.note_unread = false;
            self.flush_when_clear(stdin_open, out);
        }
    }

    pub fn on_notification(
        &mut self,
        method: &str,
        params: &Value,
        stdin_open: bool,
    ) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        if method != "session/update" {
            return out;
        }
        let Some(update) = params.get("update") else {
            return out;
        };
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return out;
        };
        if self.replaying {
            self.note_replayed(kind, update);
        }
        match kind {
            "user_message_chunk" => {}
            "agent_thought_chunk" => {
                if !self.replaying {
                    self.begin_chunk(update, &mut out.events);
                    let text = extract_chunk_text(update.get("content"));
                    self.thought_buf.push_str(&text);
                }
            }
            "agent_message_chunk" => {
                if !self.replaying {
                    self.begin_chunk(update, &mut out.events);
                    self.flush_thought(&mut out.events);
                    let text = extract_chunk_text(update.get("content"));
                    if !text.is_empty() {
                        self.message_buf.push_str(&text);
                        out.events.push(SessionEvent::PartialText {
                            text,
                            parent_id: None,
                        });
                    }
                }
            }
            "tool_call" | "tool_call_update" => {
                if !self.replaying {
                    self.handle_tool_update(update, &mut out.events);
                }
            }
            "usage_update" => {
                self.handle_usage_update(update, &mut out.events);
            }
            "session_info_update" => {
                out.title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string);
            }
            "current_mode_update" => {
                let mode_id = update
                    .get("currentModeId")
                    .or_else(|| update.get("modeId"))
                    .and_then(Value::as_str);
                if let Some(mode_id) = mode_id
                    && let Some(mode) = parse_acp_mode(mode_id)
                    && self.initialized
                    && !self.replaying
                {
                    let next_acp = canonical_acp_mode(mode_id);
                    let next_posture = if self.posture.is_lead() {
                        AgyPosture::for_lead(mode)
                    } else {
                        AgyPosture::for_stage(self.stage, mode)
                            .with_tool_guard(self.policy.has_tool_restrictions())
                    };
                    if next_acp != self.confirmed_posture.acp_mode {
                        self.confirmed_posture = next_posture;
                        self.confirmed_mode = mode;
                    }
                    if self.pending_mode_changes.is_empty() && next_acp != self.posture.acp_mode {
                        self.posture = next_posture;
                        self.requested_mode = mode;
                        out.events
                            .push(SessionEvent::PermissionModeChanged { mode });
                    }
                }
            }
            "config_option_update" => {
                self.refresh_config_options(update.get("configOptions"));
            }
            _ => {}
        }
        let answers = matches!(
            kind,
            "agent_thought_chunk" | "agent_message_chunk" | "tool_call"
        );
        if answers && !self.replaying {
            self.mark_head_acknowledged(stdin_open, &mut out);
        }
        out
    }

    pub fn on_server_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        stdin_open: bool,
    ) -> TranslatorOut {
        self.on_server_request_with_lead_refusal(id, method, params, None, stdin_open)
    }

    pub fn on_server_request_with_lead_refusal(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        lead_refusal: Option<String>,
        stdin_open: bool,
    ) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        match method {
            "session/request_permission" => {
                self.handle_permission_request(id, params, lead_refusal, &mut out);
            }
            "elicitation/create" => {
                self.handle_elicitation_request(id, params, &mut out);
            }
            _ => {
                out.replies.push(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("Method not found: {method}"),
                    },
                }));
            }
        }
        self.mark_head_acknowledged(stdin_open, &mut out);
        out
    }

    pub fn on_prompt_response(
        &mut self,
        rpc_id: u64,
        result: std::result::Result<Value, RpcError>,
        stdin_open: bool,
    ) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        match result {
            Ok(res) => {
                let stop_reason = res.get("stopReason").and_then(Value::as_str);
                let is_front = self
                    .active_prompts
                    .front()
                    .is_some_and(|slot| slot.rpc_id == rpc_id);
                if stop_reason == Some("end_turn") && self.active_prompts.len() > 1 {
                    let slot = self.remove_prompt_slot(rpc_id);
                    if let Some(slot) = &slot {
                        self.settle_debt(slot, "completed");
                    }
                    let turn_tokens =
                        extract_response_usage(&res).unwrap_or(self.current_turn_tokens);
                    self.completed_thread_tokens =
                        self.completed_thread_tokens.saturating_add(turn_tokens);
                    self.current_turn_tokens = 0;
                    if is_front {
                        self.take_in_head(&mut out.events);
                    } else if let Some(slot) = slot
                        && !slot.echoed
                    {
                        self.deliver_echo(slot.echo, &mut out.events);
                    }
                    self.flush_when_clear(stdin_open, &mut out);
                    return out;
                }
                self.flush_buffers(&mut out.events);
                let slot = self.remove_prompt_slot(rpc_id);
                let turn_tokens = extract_response_usage(&res).unwrap_or(self.current_turn_tokens);
                self.completed_thread_tokens =
                    self.completed_thread_tokens.saturating_add(turn_tokens);
                self.current_turn_tokens = 0;
                let turn_status = match stop_reason {
                    Some("cancelled") => "cancelled",
                    Some("refusal") => "failed",
                    _ => "completed",
                };
                if let Some(slot) = &slot {
                    self.settle_debt(slot, turn_status);
                }
                let slot_stopped = slot.is_some_and(|slot| slot.stopped);
                self.finish_prompt_turn(turn_status, slot_stopped, stdin_open, &mut out);
            }
            Err(err) => {
                let Some(slot) = self.remove_prompt_slot(rpc_id) else {
                    return out;
                };
                let is_stopped = slot.stopped || self.has_stopped_prompt();
                if is_ask_open_error(err.code, &err.message)
                    && !slot.echoed
                    && !self.active_prompts.is_empty()
                {
                    self.settle_debt(&slot, "failed");
                    if is_stopped {
                        if let Some(declined) = slot.echo.as_ref().and_then(declined_message) {
                            out.events.push(declined);
                        }
                    } else if self.has_pending_asks() {
                        self.held_back.push_back(QueuedPrompt {
                            text: slot.text,
                            echo: slot.echo,
                            from_person: slot.from_person,
                        });
                    } else if stdin_open && slot.ask_resends < MAX_ASK_RESENDS {
                        let prompt = QueuedPrompt {
                            text: slot.text,
                            echo: slot.echo,
                            from_person: slot.from_person,
                        };
                        self.send_prompt(prompt, false, slot.ask_resends + 1, &mut out);
                    } else if let Some(declined) = slot.echo.as_ref().and_then(declined_message) {
                        out.events.push(declined);
                    }
                    self.flush_when_clear(stdin_open, &mut out);
                    return out;
                }
                if !slot.echoed && !self.active_prompts.is_empty() {
                    self.settle_debt(&slot, "failed");
                    if let Some(declined) = slot.echo.as_ref().and_then(declined_message) {
                        out.events.push(declined);
                    }
                    self.flush_when_clear(stdin_open, &mut out);
                    return out;
                }
                self.flush_buffers(&mut out.events);
                self.completed_thread_tokens = self
                    .completed_thread_tokens
                    .saturating_add(self.current_turn_tokens);
                self.current_turn_tokens = 0;
                self.pending_deny_reasons.clear();
                out.events.push(SessionEvent::AssistantText {
                    text: format!("⚠ Antigravity request failed: {}", err.message),
                    parent_id: None,
                    injected: false,
                    auth_required: is_auth_error(&err.message),
                });
                let turn_status = if is_stopped { "cancelled" } else { "failed" };
                self.settle_debt(&slot, turn_status);
                self.finish_prompt_turn(turn_status, slot.stopped, stdin_open, &mut out);
            }
        }
        out
    }

    pub fn on_prompt_response_killed(
        &mut self,
        rpc_id: u64,
        result: std::result::Result<Value, RpcError>,
    ) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        let Some(slot) = self.remove_prompt_slot(rpc_id) else {
            return out;
        };
        self.flush_buffers(&mut out.events);
        let turn_tokens = match &result {
            Ok(res) => extract_response_usage(res).unwrap_or(self.current_turn_tokens),
            Err(_) => self.current_turn_tokens,
        };
        self.completed_thread_tokens = self.completed_thread_tokens.saturating_add(turn_tokens);
        self.current_turn_tokens = 0;
        if !slot.echoed
            && let Some(declined) = slot.echo.as_ref().and_then(declined_message)
        {
            out.events.push(declined);
        }
        out
    }

    pub fn respond_permission(
        &mut self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
        by: Option<ClientRef>,
        stdin_open: bool,
    ) -> Option<TranslatorOut> {
        let perm = self.pending_permissions.remove(request_id)?;
        let mut out = TranslatorOut::default();
        out.events.push(SessionEvent::PermissionResolved {
            request_id: request_id.to_string(),
            allow,
            withdrawn: false,
            by,
        });
        if !allow && let Some(reason) = message.map(str::trim).filter(|m| !m.is_empty()) {
            if let Some(first) = self.held_back.front_mut() {
                first.text = format!("{}\n\n{}", user_denied(reason), first.text);
            } else {
                self.pending_deny_reasons.clear();
                self.pending_deny_reasons.push_back(user_denied(reason));
            }
        }
        let option_id = if allow {
            perm.allow_option_id
        } else {
            perm.deny_option_id
        };
        out.replies
            .push(permission_selected_reply(&perm.rpc_id, &option_id));
        self.flush_when_clear(stdin_open, &mut out);
        Some(out)
    }

    pub fn answer_question(
        &mut self,
        request_id: &str,
        answers: &QuestionAnswers,
        by: Option<ClientRef>,
        stdin_open: bool,
    ) -> Option<TranslatorOut> {
        let pending = self.pending_questions.remove(request_id)?;
        let mut out = TranslatorOut::default();
        out.events.push(SessionEvent::QuestionAnswered {
            request_id: request_id.to_string(),
            withdrawn: false,
            by,
        });
        out.replies
            .push(elicitation_reply(&pending.rpc_id, &pending.fields, answers));
        self.flush_when_clear(stdin_open, &mut out);
        Some(out)
    }

    pub fn reply_as(
        &mut self,
        request_id: &str,
        reply: AskReply,
        by: ClientRef,
        stdin_open: bool,
    ) -> (AskTaken, TranslatorOut) {
        match reply {
            AskReply::Permission { allow, message } => {
                if let Some(out) = self.respond_permission(
                    request_id,
                    allow,
                    message.as_deref(),
                    Some(by),
                    stdin_open,
                ) {
                    (AskTaken::Answered, out)
                } else if self.pending_questions.contains_key(request_id) {
                    (AskTaken::OtherKind, TranslatorOut::default())
                } else {
                    (AskTaken::NotPending, TranslatorOut::default())
                }
            }
            AskReply::Answers(answers) => {
                if let Some(out) = self.answer_question(request_id, &answers, Some(by), stdin_open)
                {
                    (AskTaken::Answered, out)
                } else if self.pending_permissions.contains_key(request_id) {
                    (AskTaken::OtherKind, TranslatorOut::default())
                } else {
                    (AskTaken::NotPending, TranslatorOut::default())
                }
            }
        }
    }

    pub fn on_interrupt(&mut self) -> TranslatorOut {
        let mut out = TranslatorOut::default();
        if self.ended {
            return out;
        }
        self.pending_deny_reasons.clear();
        for queued in self.held_back.drain(..) {
            if let Some(declined) = queued.echo.as_ref().and_then(declined_message) {
                out.events.push(declined);
            }
        }
        if !self.active_prompts.is_empty() {
            for slot in &mut self.active_prompts {
                slot.stopped = true;
            }
            out.replies.push(json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": self.session_id },
            }));
        }
        out
    }

    pub fn on_eof(&mut self) -> Vec<SessionEvent> {
        self.pending_permissions.clear();
        self.pending_questions.clear();
        self.pending_mode_changes.clear();
        self.pending_deny_reasons.clear();
        let mut events = Vec::new();
        self.flush_buffers(&mut events);
        events.extend(self.decline_unread());
        self.active_prompts.clear();
        events
    }

    pub fn decline_unread(&mut self) -> Vec<SessionEvent> {
        self.ended = true;
        let (taken_in, unread): (VecDeque<_>, VecDeque<_>) =
            self.active_prompts.drain(..).partition(|slot| slot.echoed);
        self.active_prompts = taken_in;
        unread
            .into_iter()
            .map(|slot| slot.echo)
            .chain(self.held_back.drain(..).map(|queued| queued.echo))
            .filter_map(|echo| echo.as_ref().and_then(declined_message))
            .collect()
    }

    pub fn open_prompts(&self) -> Vec<OpenPrompt> {
        self.active_prompts
            .iter()
            .map(|slot| OpenPrompt {
                client_message_id: slot.echo.as_ref().and_then(|echo| match echo {
                    SessionEvent::UserMessage {
                        client_message_id, ..
                    } => client_message_id.clone(),
                    _ => None,
                }),
            })
            .collect()
    }

    fn turn_done(&self, turn_status: &str) -> SessionEvent {
        SessionEvent::TurnDone {
            cost_usd: None,
            num_turns: None,
            context_tokens: self.last_context_used,
            turn_status: Some(turn_status.to_string()),
            thread_tokens: self.total_thread_tokens(),
            cut_by: None,
        }
    }

    fn finish_prompt_turn(
        &mut self,
        turn_status: &str,
        slot_stopped: bool,
        stdin_open: bool,
        out: &mut TranslatorOut,
    ) {
        let stopped = slot_stopped || self.has_stopped_prompt();
        let turn_done = self.turn_done(turn_status);
        if self.active_prompts.is_empty() {
            self.withdraw_open_asks(stdin_open, out);
            if stopped {
                for queued in self.held_back.drain(..) {
                    if let Some(declined) = queued.echo.as_ref().and_then(declined_message) {
                        out.events.push(declined);
                    }
                }
                self.pending_deny_reasons.clear();
                out.events.push(turn_done);
            } else if self.held_back.is_empty()
                && stdin_open
                && let Some(text) = self.pending_deny_reasons.pop_front()
            {
                // WHY: `agy` ends the turn immediately on `reject_once` and has no deny-reason field,
                // so the feedback continues the same turn as a follow-up prompt without a premature TurnDone.
                let prompt = QueuedPrompt {
                    text,
                    echo: None,
                    from_person: false,
                };
                self.send_prompt(prompt, true, 0, out);
            } else {
                self.pending_deny_reasons.clear();
                out.events.push(turn_done);
                if !self.held_back.is_empty() {
                    self.flush_queued_prompts(stdin_open, out);
                }
            }
        } else {
            self.pending_deny_reasons.clear();
            out.events.push(turn_done);
            out.events.extend(self.promote_head());
        }
    }

    fn withdraw_open_asks(&mut self, stdin_open: bool, out: &mut TranslatorOut) {
        for (request_id, perm) in self.pending_permissions.drain() {
            if stdin_open {
                out.replies.push(permission_cancelled_reply(&perm.rpc_id));
            }
            out.events.push(SessionEvent::PermissionResolved {
                request_id,
                allow: false,
                withdrawn: true,
                by: None,
            });
        }
        for (request_id, pending) in self.pending_questions.drain() {
            if stdin_open {
                out.replies.push(json!({
                    "jsonrpc": "2.0",
                    "id": pending.rpc_id,
                    "result": { "action": "cancel" },
                }));
            }
            out.events.push(SessionEvent::QuestionAnswered {
                request_id,
                withdrawn: true,
                by: None,
            });
        }
    }

    fn flush_when_clear(&mut self, stdin_open: bool, out: &mut TranslatorOut) {
        if !self.has_pending_asks() && !self.held_back.is_empty() && !self.has_stopped_prompt() {
            self.flush_queued_prompts(stdin_open, out);
        }
    }

    fn flush_queued_prompts(&mut self, stdin_open: bool, out: &mut TranslatorOut) {
        if !stdin_open {
            if !self.has_unread_note() {
                for queued in self.held_back.drain(..) {
                    if let Some(declined) = queued.echo.as_ref().and_then(declined_message) {
                        out.events.push(declined);
                    }
                }
            }
            return;
        }
        while self.can_send_prompt()
            && let Some(queued) = self.held_back.pop_front()
        {
            let echoed = self.active_prompts.is_empty();
            if echoed && let Some(echo) = &queued.echo {
                out.events.push(echo.clone());
            }
            self.send_prompt(queued, echoed, 0, out);
        }
    }

    fn remove_prompt_slot(&mut self, rpc_id: u64) -> Option<PromptSlot> {
        let pos = self
            .active_prompts
            .iter()
            .position(|slot| slot.rpc_id == rpc_id)?;
        self.active_prompts.remove(pos)
    }

    fn promote_head(&mut self) -> Option<SessionEvent> {
        let head = self.active_prompts.front_mut().filter(|h| !h.echoed)?;
        head.echoed = true;
        head.echo.clone()
    }

    fn deliver_echo(&mut self, echo: Option<SessionEvent>, events: &mut Vec<SessionEvent>) {
        let writing = !self.message_buf.is_empty() || !self.thought_buf.is_empty();
        match (&mut self.owed_echoes, &self.current_message_id) {
            (Some(owed), _) => owed.echoes.extend(echo),
            (None, Some(message_id)) if writing => {
                self.owed_echoes = Some(OwedEchoes {
                    message_id: message_id.clone(),
                    echoes: echo.into_iter().collect(),
                });
            }
            _ => {
                self.flush_buffers(events);
                events.extend(echo);
            }
        }
    }

    // WHY: agy takes a steer in at once but first finishes the message it is writing, under the same id.
    fn take_in_head(&mut self, events: &mut Vec<SessionEvent>) {
        let echo = self.promote_head();
        self.deliver_echo(echo, events);
    }

    // WHY: agy replays each block of one message as its own chunk.
    fn note_replayed(&mut self, kind: &str, update: &Value) {
        match kind {
            "user_message_chunk" => {
                if std::mem::take(&mut self.replayed_reply) {
                    self.replayed.push(ReplayedTurn::default());
                }
            }
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" => {
                self.replayed_reply = true;
                let id = update.get("messageId").and_then(Value::as_str);
                if let (Some(turn), Some(id)) = (self.replayed.last_mut(), id) {
                    turn.last_message = Some(id.to_string());
                }
            }
            _ => {}
        }
    }

    pub fn replay(&mut self, rpc_id: u64) {
        self.replaying = true;
        self.load_rpc_id = Some(rpc_id);
        self.replayed.clear();
        self.replayed_reply = true;
    }

    fn begin_chunk(&mut self, update: &Value, events: &mut Vec<SessionEvent>) {
        let Some(id) = update.get("messageId").and_then(Value::as_str) else {
            return;
        };
        let open = (self.owed_echoes.as_ref().map(|owed| &owed.message_id))
            .or(self.current_message_id.as_ref());
        if open.is_some_and(|open| open != id) {
            self.flush_buffers(events);
        }
        self.current_message_id = Some(id.to_string());
    }

    fn flush_thought(&mut self, events: &mut Vec<SessionEvent>) {
        if self.thought_buf.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.thought_buf);
        if !text.trim().is_empty() {
            events.push(SessionEvent::Thinking {
                text,
                parent_id: None,
            });
        }
    }

    fn flush_message(&mut self, events: &mut Vec<SessionEvent>) {
        self.current_message_id = None;
        if self.message_buf.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.message_buf);
        events.push(SessionEvent::AssistantText {
            text,
            parent_id: None,
            injected: false,
            auth_required: false,
        });
    }

    fn flush_buffers(&mut self, events: &mut Vec<SessionEvent>) {
        self.flush_thought(events);
        self.flush_message(events);
        events.extend(self.owed_echoes.take().into_iter().flat_map(|o| o.echoes));
    }

    fn handle_tool_update(&mut self, update: &Value, events: &mut Vec<SessionEvent>) {
        let Some(call_id) = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let merged = self.merge_tool_call(call_id, update);
        if merged.raw_name.as_deref() == Some("ask_question") {
            self.suppressed_tool_calls.insert(call_id.to_string());
            return;
        }
        if self.suppressed_tool_calls.contains(call_id) {
            return;
        }
        // WHY: a background command can end while agy writes; only a new call ends the reply above it.
        if self.emitted_tool_calls.insert(call_id.to_string()) {
            self.flush_buffers(events);
            let (name, input) = normalize_tool_call(
                merged.raw_name.as_deref(),
                merged.raw_input.as_ref(),
                merged.content.as_ref(),
                merged.title.as_deref(),
            );
            events.push(SessionEvent::ToolUse {
                id: call_id.to_string(),
                name,
                input: input.to_string(),
                parent_id: None,
            });
        }

        let status = update.get("status").and_then(Value::as_str);
        if matches!(status, Some("completed" | "failed"))
            && self.completed_tool_calls.insert(call_id.to_string())
        {
            let (content, is_error) = extract_tool_result(update, status == Some("failed"));
            events.push(SessionEvent::ToolResult {
                tool_use_id: call_id.to_string(),
                content,
                is_error,
                parent_id: None,
            });
            self.cached_tool_calls.remove(call_id);
        }
    }

    fn merge_tool_call(&mut self, call_id: &str, obj: &Value) -> CachedToolCall {
        let entry = self
            .cached_tool_calls
            .entry(call_id.to_string())
            .or_default();
        if let Some(name) = extract_tool_name(obj) {
            entry.raw_name = Some(name.to_string());
        }
        if let Some(title) = obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            entry.title = Some(title.to_string());
        }
        if let Some(input) = obj
            .get("rawInput")
            .or_else(|| obj.get("args"))
            .filter(|v| !v.is_null())
        {
            entry.raw_input = Some(input.clone());
        }
        if let Some(content) = obj.get("content").filter(|v| !v.is_null()) {
            entry.content = Some(content.clone());
        }
        entry.clone()
    }

    fn handle_usage_update(&mut self, update: &Value, events: &mut Vec<SessionEvent>) {
        // WHY: ACP `usage_update.size` is the model's raw capacity rather than agy's
        // auto-compaction ceiling, so no `ContextWindow` event is emitted.
        if let Some(turn_usage) = update.pointer("/_meta/antigravity/turnUsage") {
            let input = turn_usage
                .get("inputTokens")
                .or_else(|| turn_usage.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = turn_usage
                .get("outputTokens")
                .or_else(|| turn_usage.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total = input.saturating_add(output);
            if total > 0 {
                self.current_turn_tokens = total;
            }
        }
        if let Some(used) = update.get("used").and_then(Value::as_u64) {
            let context_tokens = used.min(u32::MAX as u64) as u32;
            self.last_context_used = Some(context_tokens);
            events.push(SessionEvent::Usage {
                context_tokens,
                thread_tokens: self.total_thread_tokens(),
            });
        }
    }

    fn resolve_permission_tool_call(&mut self, params: &Value) -> (Option<String>, CachedToolCall) {
        let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
        let call_id = tool_call
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let merged = match &call_id {
            Some(cid) => self.merge_tool_call(cid, tool_call),
            None => CachedToolCall {
                raw_name: extract_tool_name(tool_call).map(str::to_string),
                title: tool_call
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                raw_input: tool_call
                    .get("rawInput")
                    .or_else(|| tool_call.get("args"))
                    .cloned(),
                content: tool_call.get("content").cloned(),
            },
        };
        (call_id, merged)
    }

    fn handle_permission_request(
        &mut self,
        id: &Value,
        params: &Value,
        lead_refusal: Option<String>,
        out: &mut TranslatorOut,
    ) {
        let (call_id, merged) = self.resolve_permission_tool_call(params);
        let (allow_option_id, deny_option_id) = permission_option_ids(params.get("options"));
        let raw_name = merged.raw_name.as_deref().unwrap_or_default();

        let action = if self.posture.is_lead() {
            if let Some(reason) = lead_refusal {
                AskAction::AutoDeny(reason)
            } else if let Some(action) = guard::user_antigravity_mcp_rule(
                &self.agy_settings_paths,
                raw_name,
                merged.raw_input.as_ref(),
                self.posture.dont_ask,
            ) {
                action
            } else if guard::is_hyprlayer_mcp_tool(raw_name, merged.raw_input.as_ref()) {
                AskAction::AutoAllow
            } else if self.posture.dont_ask {
                AskAction::AutoDeny("Permission denied in dontAsk mode".into())
            } else if self.posture.answers_asks()
                || (self.posture.answers_file_edit_asks() && guard::is_file_write_tool(raw_name))
            {
                AskAction::AutoAllow
            } else {
                AskAction::AskUser
            }
        } else {
            guard::evaluate_permission_ask(
                &self.policy,
                self.shell_check.filter(|_| self.posture.answers_asks()),
                &self.agy_settings_paths,
                raw_name,
                merged.raw_input.as_ref(),
                &self.cwd,
            )
        };

        match action {
            AskAction::AutoAllow => {
                out.replies
                    .push(permission_selected_reply(id, &allow_option_id));
            }
            AskAction::AutoDeny(reason) => {
                if (self.posture.answers_asks() || self.posture.answers_file_edit_asks())
                    && self.pending_deny_reasons.is_empty()
                    && self.denials_told < MAX_DENIALS_TOLD
                {
                    self.denials_told += 1;
                    self.pending_deny_reasons
                        .push_back(format!("Hyprlayer denied the previous tool call: {reason}"));
                }
                out.replies
                    .push(permission_selected_reply(id, &deny_option_id));
            }
            AskAction::AskUser => {
                self.flush_buffers(&mut out.events);
                let request_id = self.unique_permission_request_id(call_id.as_deref(), id);
                self.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        rpc_id: id.clone(),
                        allow_option_id,
                        deny_option_id,
                    },
                );
                let (tool_name, input) = normalize_tool_call(
                    merged.raw_name.as_deref(),
                    merged.raw_input.as_ref(),
                    merged.content.as_ref(),
                    merged.title.as_deref(),
                );
                out.events.push(SessionEvent::PermissionAsk {
                    request_id,
                    tool_name,
                    input: input.to_string(),
                    tool_use_id: call_id,
                });
            }
        }
    }

    fn handle_elicitation_request(&mut self, id: &Value, params: &Value, out: &mut TranslatorOut) {
        let (questions, fields, source) = parse_elicitation_schema(params);
        if questions.is_empty() {
            out.replies.push(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "action": "decline" },
            }));
            return;
        }
        self.flush_buffers(&mut out.events);
        let request_id = self.unique_question_request_id(params, id);
        let subject = question_subject(source.as_deref());
        self.pending_questions.insert(
            request_id.clone(),
            PendingQuestion {
                rpc_id: id.clone(),
                fields,
                source,
            },
        );
        out.events.push(SessionEvent::QuestionAsk {
            request_id,
            questions,
            subject,
        });
    }

    fn unique_permission_request_id(&self, call_id: Option<&str>, rpc_id: &Value) -> String {
        let base = match call_id {
            Some(cid) => cid.to_string(),
            None => format!("perm:{}", rpc_id_label(rpc_id)),
        };
        if self.pending_permissions.contains_key(&base)
            || self.pending_questions.contains_key(&base)
        {
            format!("{base}:{}", rpc_id_label(rpc_id))
        } else {
            base
        }
    }

    fn unique_question_request_id(&self, params: &Value, rpc_id: &Value) -> String {
        let base = params
            .get("elicitationId")
            .or_else(|| params.get("requestId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("ask:{}", rpc_id_label(rpc_id)));
        if self.pending_questions.contains_key(&base)
            || self.pending_permissions.contains_key(&base)
        {
            format!("{base}:{}", rpc_id_label(rpc_id))
        } else {
            base
        }
    }

    fn record_available_variants(&mut self, val: &Value) {
        let Some(models) = val
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
        else {
            return;
        };
        for item in models {
            if let Some(id) = item
                .get("modelId")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            {
                self.available_variant_ids.insert(id.to_string());
            }
        }
    }

    fn refresh_config_options(&mut self, config_options: Option<&Value>) {
        let Some(options) = config_options.and_then(Value::as_array) else {
            return;
        };
        let Some(model_opt) = options
            .iter()
            .find(|opt| opt.get("id").and_then(Value::as_str) == Some("model"))
        else {
            return;
        };
        let values = extract_config_option_values(model_opt.get("options"));
        if !values.is_empty() {
            self.available_base_models = values;
        }
    }
}

pub fn prompt_request(session_id: &str, rpc_id: u64, note: Option<&str>, text: &str) -> Value {
    let blocks: Vec<Value> = note
        .into_iter()
        .chain([text])
        .map(|text| json!({ "type": "text", "text": text }))
        .collect();
    json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": blocks,
        },
    })
}

pub fn is_ask_open_error(code: i64, message: &str) -> bool {
    code == -32603
        && message
            .to_ascii_lowercase()
            .contains("waiting for a permission or question answer")
}

pub fn is_auth_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn has_effort_suffix(model: &str) -> bool {
    EFFORT_SUFFIXES.iter().any(|suffix| {
        model
            .strip_suffix(suffix)
            .is_some_and(|base| !base.is_empty())
    })
}

fn parse_acp_mode(mode_id: &str) -> Option<PermissionMode> {
    match mode_id {
        "default" => Some(PermissionMode::Default),
        "accept-edits" => Some(PermissionMode::AcceptEdits),
        "auto" => Some(PermissionMode::Auto),
        "plan" => Some(PermissionMode::Plan),
        _ => None,
    }
}

fn canonical_acp_mode(mode_id: &str) -> &'static str {
    match mode_id {
        "accept-edits" => "accept-edits",
        "auto" => "auto",
        "plan" => "plan",
        _ => "default",
    }
}

fn rpc_id_label(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn extract_config_option_values(options: Option<&Value>) -> HashSet<String> {
    let mut out = HashSet::new();
    let Some(items) = options.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        if let Some(val) = item.get("value").and_then(Value::as_str) {
            out.insert(val.to_string());
        }
        if let Some(nested) = item.get("options").and_then(Value::as_array) {
            for entry in nested {
                if let Some(val) = entry.get("value").and_then(Value::as_str) {
                    out.insert(val.to_string());
                }
            }
        }
    }
    out
}

fn extract_chunk_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => map
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn extract_tool_name(obj: &Value) -> Option<&str> {
    obj.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            obj.pointer("/_meta/antigravity/toolName")
                .and_then(Value::as_str)
        })
        .filter(|name| !name.is_empty())
}

fn extract_diff_entry(content: Option<&Value>) -> Option<(Option<String>, Option<String>, String)> {
    let items = content?.as_array()?;
    items.iter().find_map(|item| {
        if item.get("type").and_then(Value::as_str) != Some("diff") {
            return None;
        }
        let path = item.get("path").and_then(Value::as_str).map(str::to_string);
        let old = item
            .get("oldText")
            .and_then(Value::as_str)
            .map(str::to_string);
        let new = item
            .get("newText")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Some((path, old, new))
    })
}

fn normalize_tool_call(
    raw_name: Option<&str>,
    raw_input: Option<&Value>,
    content: Option<&Value>,
    title: Option<&str>,
) -> (String, Value) {
    let raw = raw_name.unwrap_or("tool");
    let args = raw_input.and_then(Value::as_object);
    let field = |keys: &[&str]| -> Option<String> {
        let args = args?;
        keys.iter()
            .find_map(|key| args.get(*key)?.as_str())
            .map(str::to_string)
    };
    let diff = extract_diff_entry(content);

    match raw {
        "run_command" => {
            let mut out = Map::new();
            if let Some(cmd) = field(&["CommandLine", "command"]) {
                out.insert("command".into(), cmd.into());
            }
            if let Some(desc) = field(&["toolSummary", "description"]) {
                out.insert("description".into(), desc.into());
            }
            if let Some(cwd) = field(&["Cwd", "cwd"]) {
                out.insert("cwd".into(), cwd.into());
            }
            ("Bash".into(), Value::Object(out))
        }
        "read_file" => {
            let mut out = Map::new();
            if let Some(path) = field(&["Path", "file_path", "path"]) {
                out.insert("file_path".into(), path.into());
            }
            if let Some(start) = args.and_then(|a| a.get("StartLine")) {
                out.insert("offset".into(), start.clone());
            }
            if let Some(end) = args.and_then(|a| a.get("EndLine")) {
                out.insert("end_line".into(), end.clone());
            }
            ("Read".into(), Value::Object(out))
        }
        "write_file" | "write_to_file" => {
            let path = field(&["Path", "TargetFile", "file_path", "path"])
                .or_else(|| diff.as_ref().and_then(|(p, _, _)| p.clone()))
                .unwrap_or_default();
            if let Some((_, Some(old), new)) = diff
                .as_ref()
                .filter(|(_, old, _)| old.as_deref().is_some_and(|text| !text.is_empty()))
            {
                return (
                    "Edit".into(),
                    json!({
                        "file_path": path,
                        "old_string": old,
                        "new_string": new,
                    }),
                );
            }
            let body = field(&["Content", "CodeContent", "content"])
                .or_else(|| diff.map(|(_, _, new)| new))
                .unwrap_or_default();
            (
                "Write".into(),
                json!({ "file_path": path, "content": body }),
            )
        }
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
            let path = field(&["Path", "TargetFile", "file_path", "path"])
                .or_else(|| diff.as_ref().and_then(|(p, _, _)| p.clone()))
                .unwrap_or_default();
            let edits = args
                .and_then(|a| a.get("Edits").or_else(|| a.get("ReplacementChunks")))
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty());
            if let Some(edits) = edits {
                let normalized: Vec<Value> = edits
                    .iter()
                    .map(|entry| {
                        let old = entry
                            .get("Target")
                            .or_else(|| entry.get("TargetContent"))
                            .or_else(|| entry.get("old_string"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let new = entry
                            .get("Replacement")
                            .or_else(|| entry.get("ReplacementContent"))
                            .or_else(|| entry.get("new_string"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        json!({ "old_string": old, "new_string": new })
                    })
                    .collect();
                return (
                    "MultiEdit".into(),
                    json!({ "file_path": path, "edits": normalized }),
                );
            }
            let old = field(&["Target", "TargetContent", "old_string"])
                .or_else(|| diff.as_ref().and_then(|(_, old, _)| old.clone()))
                .unwrap_or_default();
            let new = field(&["Replacement", "ReplacementContent", "new_string"])
                .or_else(|| diff.map(|(_, _, new)| new))
                .unwrap_or_default();
            (
                "Edit".into(),
                json!({
                    "file_path": path,
                    "old_string": old,
                    "new_string": new,
                }),
            )
        }
        "call_mcp_tool" => {
            let server = field(&["ServerName", "server_name", "serverName"]).unwrap_or_default();
            let tool = field(&["ToolName", "tool_name", "toolName"]).unwrap_or_default();
            let arguments = args
                .and_then(|a| a.get("Arguments").or_else(|| a.get("arguments")))
                .cloned()
                .unwrap_or_else(|| json!({}));
            (format!("mcp__{server}__{tool}"), arguments)
        }
        "update_steps" => {
            let items = args
                .and_then(|a| {
                    a.get("steps")
                        .or_else(|| a.get("Steps"))
                        .or_else(|| a.get("todos"))
                })
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let todos: Vec<Value> = items
                .iter()
                .map(|step| {
                    let content = ["content", "step", "title", "description", "Title", "Step"]
                        .iter()
                        .find_map(|key| step.get(*key)?.as_str())
                        .unwrap_or_default();
                    let status = match step
                        .get("status")
                        .or_else(|| step.get("Status"))
                        .and_then(Value::as_str)
                        .unwrap_or("pending")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "in_progress" | "inprogress" | "running" => "in_progress",
                        "completed" | "done" => "completed",
                        "cancelled" | "canceled" => "cancelled",
                        _ => "pending",
                    };
                    json!({ "content": content, "status": status })
                })
                .collect();
            ("TodoWrite".into(), json!({ "todos": todos }))
        }
        "search_web" => {
            let query = field(&["query", "Query"]).unwrap_or_default();
            ("WebSearch".into(), json!({ "query": query }))
        }
        "invoke_subagent" => {
            let mut out = Map::new();
            if let Some(role) = field(&["Role", "TypeName"]) {
                out.insert("description".into(), role.into());
            }
            if let Some(prompt) = field(&["Prompt"]) {
                out.insert("prompt".into(), prompt.into());
            }
            if let Some(kind) = field(&["TypeName"]) {
                out.insert("subagent_type".into(), kind.into());
            }
            ("Task".into(), Value::Object(out))
        }
        "ask_question" => {
            let mut out = match raw_input {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            if let Some(questions) = out.get_mut("questions").and_then(Value::as_array_mut) {
                for entry in questions {
                    if let Some(obj) = entry.as_object_mut()
                        && let Some(q) = obj.get("question").and_then(Value::as_str)
                    {
                        let stripped = strip_question_source(q).1.to_string();
                        obj.insert("question".into(), Value::String(stripped));
                    }
                }
            }
            if let Some(t) = out.get("title").and_then(Value::as_str) {
                let stripped = strip_question_source(t).1.to_string();
                out.insert("title".into(), Value::String(stripped));
            }
            if out.is_empty()
                && let Some(title) = title
            {
                out.insert("title".into(), strip_question_source(title).1.into());
            }
            ("ask_question".into(), Value::Object(out))
        }
        other => {
            let mut out = match raw_input {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            if out.is_empty()
                && let Some(title) = title
            {
                out.insert("title".into(), title.into());
            }
            if let Some((path, old, new)) = diff {
                out.insert(
                    "diff".into(),
                    json!({ "path": path, "old_string": old, "new_string": new }),
                );
            }
            (other.to_string(), Value::Object(out))
        }
    }
}

fn extract_tool_result(update: &Value, status_failed: bool) -> (String, bool) {
    let raw_output = update.get("rawOutput");
    let exit_code = raw_output.and_then(|out| {
        out.get("exitCode")
            .or_else(|| out.get("exit_code"))
            .or_else(|| out.get("ExitCode"))
            .and_then(Value::as_i64)
    });
    let is_error = status_failed || exit_code.is_some_and(|code| code != 0);

    let from_content = update
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item.get("type").and_then(Value::as_str) {
                    Some("content") => item
                        .pointer("/content/text")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    Some("text") => item.get("text").and_then(Value::as_str).map(str::to_string),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty());

    let text = from_content.unwrap_or_else(|| format_raw_output(raw_output));
    let formatted = match exit_code.filter(|&code| code != 0 && !text.starts_with("Exit code ")) {
        Some(code) if text.is_empty() => format!("Exit code {code}"),
        Some(code) => format!("Exit code {code}\n{text}"),
        None => text,
    };
    (formatted, is_error)
}

fn format_raw_output(raw_output: Option<&Value>) -> String {
    match raw_output {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => {
            for key in ["output", "content", "text", "message", "error"] {
                if let Some(s) = map.get(key).and_then(Value::as_str)
                    && !s.is_empty()
                {
                    return s.to_string();
                }
            }
            let stdout = map
                .get("stdout")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let stderr = map
                .get("stderr")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match (stdout.is_empty(), stderr.is_empty()) {
                (false, false) => format!("{stdout}\n{stderr}"),
                (false, true) => stdout.to_string(),
                (true, false) => stderr.to_string(),
                (true, true) => Value::Object(map.clone()).to_string(),
            }
        }
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn extract_response_usage(res: &Value) -> Option<u64> {
    let usage = res.get("usage")?;
    let input = usage
        .get("inputTokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = usage
        .get("outputTokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    match (input, output) {
        (Some(i), Some(o)) => Some(i.saturating_add(o)),
        (Some(i), None) => Some(i),
        (None, Some(o)) => Some(o),
        (None, None) => usage
            .get("totalTokens")
            .or_else(|| usage.get("total_tokens"))
            .and_then(Value::as_u64),
    }
}

fn permission_option_ids(options: Option<&Value>) -> (String, String) {
    let items = options
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let by_kind = |kind: &str| {
        items
            .iter()
            .find(|opt| opt.get("kind").and_then(Value::as_str) == Some(kind))
            .and_then(|opt| opt.get("optionId").and_then(Value::as_str))
            .map(str::to_string)
    };
    let allow = by_kind("allow_once")
        .or_else(|| by_kind("allow_always"))
        .or_else(|| {
            items
                .iter()
                .filter_map(|opt| opt.get("optionId").and_then(Value::as_str))
                .find(|id| id.to_ascii_lowercase().contains("allow"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "allow_once".to_string());
    let deny = by_kind("reject_once")
        .or_else(|| by_kind("reject_always"))
        .or_else(|| {
            items
                .iter()
                .filter_map(|opt| opt.get("optionId").and_then(Value::as_str))
                .find(|id| {
                    let lower = id.to_ascii_lowercase();
                    lower.contains("reject") || lower.contains("deny")
                })
                .map(str::to_string)
        })
        .unwrap_or_else(|| "reject_once".to_string());
    (allow, deny)
}

fn permission_selected_reply(rpc_id: &Value, option_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "result": {
            "outcome": {
                "outcome": "selected",
                "optionId": option_id,
            }
        },
    })
}

fn permission_cancelled_reply(rpc_id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "result": {
            "outcome": { "outcome": "cancelled" }
        },
    })
}

pub fn strip_question_source(text: &str) -> (Option<String>, &str) {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return (None, text);
    };
    let Some((tag, after)) = rest.split_once(']') else {
        return (None, text);
    };
    let Some((kind, id)) = tag.split_once(':') else {
        return (None, text);
    };
    if matches!(kind, "relay" | "workstream")
        && !id.is_empty()
        && !id.chars().any(char::is_whitespace)
    {
        return (Some(format!("{kind}:{id}")), after.trim_start());
    }
    (None, text)
}

fn question_subject(source: Option<&str>) -> Option<QuestionSubject> {
    let (kind, id) = source?.split_once(':')?;
    let workstream_id = id.trim();
    (kind.trim() == "workstream" && !workstream_id.is_empty()).then(|| QuestionSubject {
        workstream_id: workstream_id.to_string(),
        archive: false,
    })
}

fn parse_elicitation_schema(
    params: &Value,
) -> (Vec<Question>, Vec<PendingQuestionField>, Option<String>) {
    let Some(props) = params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object)
    else {
        return (Vec::new(), Vec::new(), None);
    };
    let (fallback_source, fallback_message) = match params.get("message").and_then(Value::as_str) {
        Some(msg) => {
            let (src, stripped) = strip_question_source(msg);
            (src, Some(stripped))
        }
        None => (None, None),
    };

    let mut keys: Vec<&String> = props
        .keys()
        .filter(|key| !key.ends_with("_other"))
        .collect();
    keys.sort_by_key(|key| question_key_order(key));

    let mut questions = Vec::with_capacity(keys.len());
    let mut fields = Vec::with_capacity(keys.len());
    let mut source: Option<String> = None;

    for key in keys {
        let Some(prop) = props.get(key) else {
            continue;
        };
        let raw_title = prop
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_description = prop
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let title = raw_title.map(|t| {
            let (src, stripped) = strip_question_source(t);
            if source.is_none() {
                source = src;
            }
            stripped
        });
        let description = raw_description.map(|d| {
            let (src, stripped) = strip_question_source(d);
            if source.is_none() {
                source = src;
            }
            stripped
        });
        let (question_text, header) = match (title, description) {
            (Some(t), Some(d)) => (d.to_string(), t.to_string()),
            (Some(t), None) => (t.to_string(), String::new()),
            (None, Some(d)) => (d.to_string(), String::new()),
            (None, None) => (
                fallback_message
                    .filter(|_| props.len() == 1)
                    .unwrap_or(key.as_str())
                    .to_string(),
                String::new(),
            ),
        };
        let multi_select = prop.get("type").and_then(Value::as_str) == Some("array");
        let option_source = if multi_select {
            prop.get("items").unwrap_or(prop)
        } else {
            prop
        };
        let parsed_options = parse_schema_options(option_source);
        let ui_options: Vec<QuestionOption> =
            parsed_options.iter().map(|(_, opt)| opt.clone()).collect();
        let value_map: Vec<(String, String)> = parsed_options
            .into_iter()
            .map(|(val, opt)| (val, opt.label))
            .collect();
        let other_name = format!("{key}_other");
        let other_key = props.contains_key(&other_name).then_some(other_name);

        questions.push(Question {
            question: question_text.clone(),
            header,
            multi_select,
            options: ui_options,
        });
        fields.push(PendingQuestionField {
            key: key.clone(),
            question_text,
            multi_select,
            options: value_map,
            other_key,
        });
    }

    (questions, fields, source.or(fallback_source))
}

fn user_denied(reason: &str) -> String {
    format!("The user denied the previous tool call with this feedback: {reason}")
}

fn question_key_order(key: &str) -> (u8, u64, &str) {
    let digits_start = key
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |idx| idx + 1);
    match key[digits_start..].parse::<u64>() {
        Ok(num) => (0, num, key),
        Err(_) => (1, 0, key),
    }
}

fn parse_schema_options(schema: &Value) -> Vec<(String, QuestionOption)> {
    if let Some(entries) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        return entries
            .iter()
            .filter_map(|entry| {
                let value = entry
                    .get("const")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        entry
                            .get("enum")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                    })
                    .or_else(|| entry.get("title").and_then(Value::as_str))?;
                let label = entry
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(value)
                    .to_string();
                let description = entry
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Some((value.to_string(), QuestionOption { label, description }))
            })
            .collect();
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let names = schema.get("enumNames").and_then(Value::as_array);
        return values
            .iter()
            .enumerate()
            .filter_map(|(i, val)| {
                let value = val.as_str()?;
                let label = names
                    .and_then(|arr| arr.get(i))
                    .and_then(Value::as_str)
                    .unwrap_or(value)
                    .to_string();
                Some((
                    value.to_string(),
                    QuestionOption {
                        label,
                        description: String::new(),
                    },
                ))
            })
            .collect();
    }
    Vec::new()
}

fn split_multi_select_answer(
    raw: &str,
    options: &[(String, String)],
) -> (Vec<String>, Vec<String>) {
    let mut selected = Vec::new();
    let mut custom = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let best = options
            .iter()
            .flat_map(|(val, label)| {
                [label.as_str(), val.as_str()]
                    .into_iter()
                    .filter(|pat| !pat.is_empty())
                    .filter_map(|pat| {
                        let after = rest.strip_prefix(pat)?;
                        let next = if after.is_empty() {
                            Some("")
                        } else {
                            after.strip_prefix(", ").map(str::trim_start)
                        }?;
                        Some((pat.len(), val.as_str(), next))
                    })
            })
            .max_by_key(|(len, _, _)| *len);
        if let Some((_, val, next)) = best {
            selected.push(val.to_string());
            rest = next;
        } else {
            let (segment, next) = match rest.split_once(", ") {
                Some((head, tail)) => (head.trim(), tail.trim_start()),
                None => (rest.trim(), ""),
            };
            if !segment.is_empty() {
                custom.push(segment.to_string());
            }
            rest = next;
        }
    }
    (selected, custom)
}

fn elicitation_reply(
    rpc_id: &Value,
    fields: &[PendingQuestionField],
    answers: &QuestionAnswers,
) -> Value {
    if answers.is_empty() {
        return json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "action": "decline" },
        });
    }
    let mut content = Map::new();
    for field in fields {
        let Some(raw) = answers
            .get(&field.question_text)
            .or_else(|| answers.get(&field.key))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let match_option = |candidate: &str| -> Option<&str> {
            let trimmed = candidate.trim();
            field
                .options
                .iter()
                .find(|(val, label)| label == trimmed || val == trimmed)
                .map(|(val, _)| val.as_str())
        };
        if field.multi_select {
            let (mut selected, custom) = split_multi_select_answer(raw, &field.options);
            if !custom.is_empty() {
                if let Some(other_key) = &field.other_key {
                    content.insert(other_key.clone(), json!(custom.join(", ")));
                } else {
                    selected.extend(custom);
                }
            }
            if !selected.is_empty() {
                content.insert(field.key.clone(), json!(selected));
            }
        } else if field.options.is_empty() {
            content.insert(field.key.clone(), json!(raw));
        } else if let Some(val) = match_option(raw) {
            content.insert(field.key.clone(), json!(val));
        } else if let Some(other_key) = &field.other_key {
            if let Some((other_val, _)) = field
                .options
                .iter()
                .find(|(val, _)| val.eq_ignore_ascii_case("other") || val == "__other__")
            {
                content.insert(field.key.clone(), json!(other_val));
            }
            content.insert(other_key.clone(), json!(raw));
        } else {
            content.insert(field.key.clone(), json!(raw));
        }
    }
    if content.is_empty() {
        return json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "action": "decline" },
        });
    }
    json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "result": {
            "action": "accept",
            "content": Value::Object(content),
        },
    })
}
