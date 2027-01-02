use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::agent::{Pace, declined_message};
use crate::claude::driver::PermissionMode;
use crate::claude::events::SessionEvent;
use crate::codex::PriorTurns;
use crate::store::session_event_codec::questions_from_value;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        result: Result<Value, String>,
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

pub(crate) fn is_auto_reviewer(reviewer: &str) -> bool {
    matches!(reviewer, "auto_review" | "guardian_subagent")
}

pub(crate) fn configured_approvals_reviewer(config_reply: &Value) -> Option<&str> {
    config_reply
        .pointer("/config/approvals_reviewer")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(crate) fn requires_auto_review(requirements_reply: &Value) -> bool {
    requirements_reply
        .pointer("/requirements/autoReview/requiredOnModels")
        .and_then(Value::as_array)
        .is_some_and(|models| !models.is_empty())
}

pub(crate) fn keeps_configured_reviewer(
    config_reply: Option<&Value>,
    requirements_reply: Option<&Value>,
) -> bool {
    config_reply
        .and_then(configured_approvals_reviewer)
        .is_some_and(|reviewer| reviewer != "user")
        || requirements_reply.is_some_and(requires_auto_review)
}

pub fn decode_line(line: &str) -> Option<Incoming> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let obj = v.as_object()?;
    let method = obj.get("method").and_then(Value::as_str);

    match (method, obj.get("id")) {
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
                Some(e) => Err(e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("codex request failed")
                    .to_string()),
                None => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
            };
            Some(Incoming::Response { id, result })
        }
        (None, None) => None,
    }
}

pub fn approval_posture(mode: PermissionMode) -> (&'static str, &'static str) {
    match mode {
        PermissionMode::Default => ("untrusted", "workspace-write"),
        PermissionMode::AcceptEdits => ("never", "workspace-write"),
        PermissionMode::Plan => ("on-request", "read-only"),
        PermissionMode::Auto => ("on-request", "workspace-write"),
        PermissionMode::DontAsk => ("never", "read-only"),
        PermissionMode::BypassPermissions => ("never", "danger-full-access"),
    }
}

/// Codex's native guardrail primitive. Unlike Claude, codex has no per-command
/// allow/deny; a stage's intent is lowered onto this sandbox + approval posture.
/// `network_access` only bites under `workspace-write` (the other sandboxes fix
/// network on their own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexPosture {
    pub approval_policy: &'static str,
    pub sandbox: &'static str,
    pub network_access: bool,
}

impl CodexPosture {
    pub fn from_permission_mode(mode: PermissionMode) -> Self {
        let (approval_policy, sandbox) = approval_posture(mode);
        Self {
            approval_policy,
            sandbox,
            network_access: sandbox == "workspace-write",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollabMode {
    Plan,
    Default,
}

impl CollabMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CollabMode::Plan => "plan",
            CollabMode::Default => "default",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingQuestion {
    pub rpc_id: Value,
    pub by_text: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalKind {
    CommandExecution,
    FileChange,
    Permissions { requested: Value },
    McpToolCall,
    Legacy,
}

struct ChildAgent {
    /// The spawn call's id, which the sub-agent's own tool calls sit under.
    call: String,
    running: bool,
}

#[derive(Debug, Clone)]
pub struct Steer {
    pub client: String,
    pub text: String,
    pub echo: SessionEvent,
    sent: bool,
    person: bool,
    now: bool,
}

#[derive(Default)]
pub struct Translator {
    root_thread_id: Option<String>,
    root_rpc: Option<u64>,
    pub active_turn: Option<String>,
    pub requested_turn: Option<String>,
    pub pending_turn_starts: HashSet<u64>,
    /// A start codex accepted without naming its turn (`thread/compact/start` answers `{}`):
    /// the turn exists from here, and its id arrives with its turn/started.
    pub unnamed_turn_started: bool,
    pub deferred_interrupt: Option<u64>,
    started_tools: HashSet<String>,
    // Child transcript events stay hidden, but file-change approvals omit the
    // proposed patch and need the preceding item/started payload for context.
    child_file_change_inputs: HashMap<(String, String), Map<String, Value>>,
    /// Spawned sub-agents by their thread id.
    children: HashMap<String, ChildAgent>,
    context_window_sent: bool,
    /// The thread's last reported total; `thread/resume` reports it again.
    pub thread_tokens: Option<u32>,
    pub pending_approvals: HashMap<String, (Value, ApprovalKind)>,
    pub pending_questions: HashMap<String, PendingQuestion>,
    pub user_turns: usize,
    // Root turn ids, oldest first, for a paginated thread's `thread/revert`.
    // `None` unless they line up with the turn-starting user messages.
    pub turn_ids: Option<Vec<String>>,
    pub collab_mode: Option<String>,
    /// Ordinals of user messages that joined a running turn; codex reverts whole turns.
    pub steered: Vec<usize>,
    last_user_turn: Option<String>,
    steering: Vec<Steer>,
    open_tools: HashSet<String>,
    joining: usize,
    // codex reports one failure as both `error` and a failed `turn/completed`.
    error_reported: bool,
}

impl Translator {
    pub fn resumed(prior: &PriorTurns) -> Self {
        Self {
            user_turns: prior.messages,
            steered: prior.joined.clone(),
            ..Self::default()
        }
    }

    pub fn set_root_thread_id(&mut self, thread_id: String) {
        self.root_thread_id = Some(thread_id);
    }

    pub fn rewound_to(&mut self, ordinal: usize) {
        let kept = ordinal.saturating_sub(1);
        self.user_turns = kept;
        self.steered.retain(|&s| s <= kept);
        self.last_user_turn = None;
        if let Some(ids) = &mut self.turn_ids {
            ids.truncate(kept.saturating_sub(self.steered.len()));
        }
    }

    /// The 1-based turn a user message opened, or `None` when it joined one already running.
    pub fn turn_of(&self, ordinal: usize) -> Option<usize> {
        if self.steered.contains(&ordinal) {
            return None;
        }
        Some(ordinal - self.steered.iter().filter(|&&s| s < ordinal).count())
    }

    pub fn turns(&self) -> usize {
        self.user_turns.saturating_sub(self.steered.len())
    }

    pub(crate) fn hold(&mut self, client: String, text: String, echo: SessionEvent, pace: Pace) {
        self.steering.push(Steer {
            client,
            text,
            echo,
            sent: false,
            person: pace.is_person(),
            now: pace == Pace::Now,
        });
    }

    pub fn restarts(&self) -> bool {
        self.steering.iter().any(|s| s.now)
    }

    pub fn mark_waiting(&mut self, now: bool) {
        self.steering.iter_mut().for_each(|s| s.now = now);
    }

    pub fn take_steer(&mut self, client_id: &str) -> Option<SessionEvent> {
        let at = self.steering.iter().position(|s| s.client == client_id)?;
        Some(self.steering.remove(at).echo)
    }

    pub fn waiting(&self) -> Vec<String> {
        self.steering.iter().map(|s| s.client.clone()).collect()
    }

    pub fn withdraw(&mut self, client_id: &str) -> bool {
        let held = self
            .steering
            .iter()
            .position(|s| s.client == client_id && !s.sent);
        held.map(|at| self.steering.remove(at)).is_some()
    }

    pub fn root_thread_id(&self) -> &str {
        self.root_thread_id.as_deref().unwrap_or_default()
    }

    fn track_tools_and_tell_step_end(&mut self, method: &str, p: &Value) -> bool {
        let text = |key: &str| p.pointer(key).and_then(Value::as_str).unwrap_or_default();
        let id = text("/item/id");
        match (method, text("/item/type")) {
            ("item/started", "userMessage" | "agentMessage" | "reasoning" | "plan") => false,
            ("item/started", _) => {
                self.open_tools.insert(id.to_string());
                false
            }
            ("item/completed", kind) => {
                self.open_tools.remove(id);
                kind != "userMessage"
            }
            _ => false,
        }
    }

    pub fn holds_a_persons(&self) -> bool {
        self.steering.iter().any(|s| s.person && !s.sent)
    }

    pub fn in_turn(&self) -> bool {
        self.running_turn().is_some() || self.turn_starting()
    }

    pub fn release_after(&mut self, method: &str, p: &Value) -> Option<(String, Vec<Steer>)> {
        if !self.accepts_notification(p) {
            return None;
        }
        let step_ended = self.track_tools_and_tell_step_end(method, p);
        self.release(step_ended)
    }

    // WHY: codex reads a steer only at its next step and cannot give one back, so a message is
    // kept here until a step ends, or handed over at once while a tool holds the step open.
    pub fn release(&mut self, step_ended: bool) -> Option<(String, Vec<Steer>)> {
        let turn = self
            .active_turn
            .clone()
            .filter(|_| !self.restarts() && (step_ended || !self.open_tools.is_empty()))?;
        let due: Vec<Steer> = self
            .steering
            .iter_mut()
            .filter(|s| !s.sent)
            .map(|s| {
                s.sent = true;
                s.clone()
            })
            .collect();
        (!due.is_empty()).then_some((turn, due))
    }

    pub fn take_restart(&mut self) -> Option<Vec<Steer>> {
        let cut = self.restarts();
        let unread = std::mem::take(&mut self.steering);
        self.joining = unread.len().saturating_sub(1);
        (cut && !unread.is_empty()).then_some(unread)
    }

    pub fn forget_steers(&mut self) {
        self.steering.clear();
    }

    pub fn decline_steers(&mut self) -> Vec<SessionEvent> {
        self.steering
            .drain(..)
            .filter_map(|s| declined_message(&s.echo))
            .collect()
    }

    fn turn_start_answered(&mut self, rpc_id: u64, result: &Result<Value, String>) {
        if !self.pending_turn_starts.remove(&rpc_id) {
            return;
        }
        match result
            .as_ref()
            .map(|r| r.pointer("/turn/id").and_then(Value::as_str))
        {
            Ok(Some(turn)) => self.requested_turn = Some(turn.to_string()),
            Ok(None) => self.unnamed_turn_started = true,
            Err(_) => self.joining = 0,
        }
        if !self.turn_starting() && self.running_turn().is_none() {
            self.deferred_interrupt = None;
            self.mark_waiting(false);
        }
    }

    /// A start codex has yet to answer, or one it accepted whose turn/started is still to come.
    pub fn turn_starting(&self) -> bool {
        !self.pending_turn_starts.is_empty()
            || self.requested_turn.is_some()
            || self.unnamed_turn_started
    }

    pub fn running_turn(&self) -> Option<&str> {
        self.active_turn
            .as_deref()
            .or(self.requested_turn.as_deref())
    }

    pub fn started_turn_interrupt(&mut self) -> Option<Value> {
        self.active_turn.as_ref()?;
        let id = self.deferred_interrupt.take()?;
        self.interrupt_line(id)
    }

    pub fn interrupt_line(&self, id: u64) -> Option<Value> {
        let turn = self.active_turn.as_deref()?;
        Some(json!({
            "id": id,
            "method": "turn/interrupt",
            "params": { "threadId": self.root_thread_id, "turnId": turn },
        }))
    }

    // codex replays thread history right behind a resume response, so the read
    // loop arms the root filter itself before decoding the next line — the
    // request task's await lands too late.
    pub fn expect_root_thread_from(&mut self, rpc_id: u64) {
        self.root_rpc = Some(rpc_id);
    }

    pub fn observe_response(&mut self, rpc_id: u64, result: &Result<Value, String>) {
        self.turn_start_answered(rpc_id, result);
        if self.root_rpc != Some(rpc_id) {
            return;
        }
        self.root_rpc = None;
        if let Ok(value) = result {
            if let Some(thread_id) = value
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
            {
                self.set_root_thread_id(thread_id.to_string());
            }
            // Only a codex 0.156+ resume reports it.
            if let Some(mode) = value
                .get("collaborationMode")
                .and_then(|c| c.get("mode"))
                .and_then(Value::as_str)
            {
                self.collab_mode = Some(mode.to_string());
            }
        }
    }

    pub fn accepts_notification(&self, p: &Value) -> bool {
        let Some(root_thread_id) = self.root_thread_id.as_deref() else {
            return true;
        };
        match p.get("threadId") {
            None => true,
            Some(Value::String(thread_id)) => thread_id == root_thread_id,
            Some(_) => false,
        }
    }

    pub(crate) fn is_child_thread(&self, p: &Value) -> bool {
        let Some(root_thread_id) = self.root_thread_id.as_deref() else {
            return false;
        };
        p.get("threadId")
            .and_then(Value::as_str)
            .is_some_and(|thread_id| thread_id != root_thread_id)
    }

    fn observe_child_notification(&mut self, method: &str, p: &Value) {
        let Some(thread_id) = p.get("threadId").and_then(Value::as_str) else {
            return;
        };
        match method {
            "item/started" => {
                let item = p.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) != Some("fileChange") {
                    return;
                }
                let Some((item_id, _, Value::Object(input))) = tool_call(item) else {
                    return;
                };
                self.child_file_change_inputs
                    .insert((thread_id.to_string(), item_id), input);
            }
            "item/completed" => {
                let item_id = p.get("itemId").and_then(Value::as_str).or_else(|| {
                    p.get("item")
                        .and_then(|item| item.get("id"))
                        .and_then(Value::as_str)
                });
                if let Some(item_id) = item_id {
                    self.child_file_change_inputs
                        .remove(&(thread_id.to_string(), item_id.to_string()));
                }
            }
            "turn/completed" | "thread/closed" => {
                self.child_file_change_inputs
                    .retain(|(cached_thread_id, _), _| cached_thread_id != thread_id);
            }
            _ => {}
        }
    }

    fn take_child_file_change_input(&mut self, p: &Value) -> Option<Map<String, Value>> {
        if !self.is_child_thread(p) {
            return None;
        }
        let thread_id = p.get("threadId").and_then(Value::as_str)?;
        let item_id = p.get("itemId").and_then(Value::as_str)?;
        self.child_file_change_inputs
            .remove(&(thread_id.to_string(), item_id.to_string()))
    }

    pub fn notification(&mut self, method: &str, p: &Value) -> Vec<SessionEvent> {
        if method == "serverRequest/resolved" {
            return p
                .get("requestId")
                .map(|rpc_id| self.settle(rpc_id))
                .unwrap_or_default();
        }
        if !self.accepts_notification(p) {
            self.observe_child_notification(method, p);
            if method == "error"
                && let Some(msg) = error_text(p)
            {
                return vec![SessionEvent::AssistantText {
                    text: format!("⚠ Codex sub-agent error: {msg}"),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                }];
            }
            return self.child_notification(method, p);
        }
        match method {
            "turn/started" => {
                self.error_reported = false;
                self.unnamed_turn_started = false;
                self.active_turn = p
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let (Some(ids), Some(id)) = (&mut self.turn_ids, &self.active_turn)
                    && !ids.contains(id)
                {
                    ids.push(id.clone());
                }
                Vec::new()
            }
            "turn/completed" => {
                self.child_file_change_inputs.clear();
                self.active_turn = None;
                self.requested_turn = None;
                self.unnamed_turn_started = false;
                self.open_tools.clear();
                let raw_status = p
                    .get("turn")
                    .and_then(|t| t.get("status"))
                    .and_then(Value::as_str);
                let status = raw_status.unwrap_or("completed");
                let mut out = match self.restarts() {
                    true => Vec::new(),
                    false => self.decline_steers(),
                };
                let error = p.get("turn").and_then(|t| t.get("error"));
                let msg = error.and_then(|e| e.get("message")).and_then(Value::as_str);
                if let (true, false, Some(msg)) = (status == "failed", self.error_reported, msg) {
                    out.push(SessionEvent::AssistantText {
                        text: format!("⚠ Codex error: {msg}"),
                        parent_id: None,
                        injected: false,
                        auth_required: error.is_some_and(is_auth_failure),
                    });
                }
                out.push(SessionEvent::TurnDone {
                    cost_usd: None,
                    num_turns: None,
                    context_tokens: None,
                    turn_status: raw_status.map(str::to_string),
                    thread_tokens: self.thread_tokens,
                    cut_by: None,
                });
                out
            }
            "item/agentMessage/delta" => {
                let delta = p.get("delta").and_then(Value::as_str).unwrap_or_default();
                if delta.is_empty() {
                    Vec::new()
                } else {
                    vec![SessionEvent::PartialText {
                        text: delta.to_string(),
                        parent_id: None,
                    }]
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => Vec::new(),
            "item/commandExecution/outputDelta" => Vec::new(),
            // Codex marks plan deltas experimental and may not match the completed item.
            "item/plan/delta" => Vec::new(),
            "item/autoApprovalReview/started"
            | "item/autoApprovalReview/completed"
            | "autoApprovalReview/strictReviewRequired" => Vec::new(),
            "item/started" => self.item_started(p.get("item").unwrap_or(&Value::Null)),
            "item/completed" => self.item_completed(
                p.get("item").unwrap_or(&Value::Null),
                p.get("turnId").and_then(Value::as_str),
            ),
            "turn/plan/updated" => plan_events(p),
            "thread/tokenUsage/updated" => self.token_usage(p),
            "error" => match error_text(p) {
                Some(msg) => {
                    self.error_reported = true;
                    vec![SessionEvent::AssistantText {
                        text: format!("⚠ Codex error: {msg}"),
                        parent_id: None,
                        injected: false,
                        auth_required: p.get("error").is_some_and(is_auth_failure),
                    }]
                }
                None => Vec::new(),
            },
            "thread/settings/updated" => {
                let was_planning = self.collab_mode.as_deref() == Some("plan");
                self.collab_mode = p
                    .get("threadSettings")
                    .and_then(|s| s.get("collaborationMode"))
                    .and_then(|c| c.get("mode"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let planning = self.collab_mode.as_deref() == Some("plan");
                if planning == was_planning {
                    Vec::new()
                } else {
                    vec![SessionEvent::PlanModeChanged { active: planning }]
                }
            }
            _ => {
                note_unhandled(method);
                Vec::new()
            }
        }
    }

    /// An ask codex withdrew itself, as an interrupt does; one the user answered is already gone.
    fn settle(&mut self, rpc_id: &Value) -> Vec<SessionEvent> {
        let approval = self
            .pending_approvals
            .iter()
            .find(|(_, (id, _))| id == rpc_id)
            .map(|(request_id, _)| request_id.clone());
        if let Some(request_id) = approval {
            self.pending_approvals.remove(&request_id);
            return vec![SessionEvent::PermissionResolved {
                request_id,
                allow: false,
                withdrawn: true,
                by: None,
            }];
        }
        let question = self
            .pending_questions
            .iter()
            .find(|(_, q)| &q.rpc_id == rpc_id)
            .map(|(request_id, _)| request_id.clone());
        question
            .map(|request_id| {
                self.pending_questions.remove(&request_id);
                SessionEvent::QuestionAnswered {
                    request_id,
                    withdrawn: true,
                    by: None,
                }
            })
            .into_iter()
            .collect()
    }

    pub fn server_request(&mut self, id: &Value, method: &str, p: &Value) -> Vec<SessionEvent> {
        // Parallel child questions cannot share the root UI's single question
        // slot. Returning no event makes the driver answer this request empty.
        if method == "item/tool/requestUserInput" && self.is_child_thread(p) {
            return Vec::new();
        }
        match method {
            "item/commandExecution/requestApproval" => {
                let request_id = approval_request_id(p, id);
                self.pending_approvals.insert(
                    request_id.clone(),
                    (id.clone(), ApprovalKind::CommandExecution),
                );
                let mut input = Map::new();
                if let Some(c) = p.get("command") {
                    input.insert("command".into(), c.clone());
                }
                if let Some(c) = p.get("cwd") {
                    input.insert("cwd".into(), c.clone());
                }
                if let Some(r) = p.get("reason").filter(|r| !r.is_null()) {
                    input.insert("reason".into(), r.clone());
                }
                vec![SessionEvent::PermissionAsk {
                    request_id,
                    tool_use_id: self.gated_call(p),
                    tool_name: "Bash".into(),
                    input: Value::Object(input).to_string(),
                    always_ask: false,
                }]
            }
            "item/fileChange/requestApproval" => {
                let request_id = approval_request_id(p, id);
                self.pending_approvals
                    .insert(request_id.clone(), (id.clone(), ApprovalKind::FileChange));
                let mut input = self.take_child_file_change_input(p).unwrap_or_default();
                if let Some(r) = p.get("reason").filter(|r| !r.is_null()) {
                    input.insert("reason".into(), r.clone());
                }
                if let Some(r) = p.get("grantRoot").filter(|r| !r.is_null()) {
                    input.insert("grant_root".into(), r.clone());
                }
                vec![SessionEvent::PermissionAsk {
                    request_id,
                    tool_use_id: self.gated_call(p),
                    tool_name: "Edit".into(),
                    input: Value::Object(input).to_string(),
                    always_ask: false,
                }]
            }
            "item/permissions/requestApproval" => {
                let request_id = approval_request_id(p, id);
                let requested = p.get("permissions").cloned().unwrap_or(json!({}));
                self.pending_approvals.insert(
                    request_id.clone(),
                    (
                        id.clone(),
                        ApprovalKind::Permissions {
                            requested: requested.clone(),
                        },
                    ),
                );
                vec![SessionEvent::PermissionAsk {
                    request_id,
                    tool_use_id: self.gated_call(p),
                    tool_name: "Permissions".into(),
                    input: json!({
                        "cwd": p.get("cwd").cloned().unwrap_or(Value::Null),
                        "reason": p.get("reason").cloned().unwrap_or(Value::Null),
                        "permissions": requested,
                    })
                    .to_string(),
                    always_ask: false,
                }]
            }
            "execCommandApproval" | "applyPatchApproval" => {
                let request_id = p
                    .get("callId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| id.to_string());
                self.pending_approvals
                    .insert(request_id.clone(), (id.clone(), ApprovalKind::Legacy));
                let (tool_name, input) = if method == "execCommandApproval" {
                    (
                        "Bash",
                        json!({
                            "command": join_argv(p.get("command")),
                            "cwd": p.get("cwd").cloned().unwrap_or(Value::Null),
                        }),
                    )
                } else {
                    (
                        "Edit",
                        json!({ "file_changes": p.get("fileChanges").cloned().unwrap_or(json!({})) }),
                    )
                };
                vec![SessionEvent::PermissionAsk {
                    request_id,
                    tool_use_id: None,
                    tool_name: tool_name.into(),
                    input: input.to_string(),
                    always_ask: false,
                }]
            }
            "item/tool/requestUserInput" => {
                let request_id = approval_request_id(p, id);
                let questions = p
                    .get("questions")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut by_text = HashMap::new();
                let ui: Vec<Value> = questions
                    .iter()
                    .map(|q| {
                        let text = q
                            .get("question")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if let Some(qid) = q.get("id").and_then(Value::as_str) {
                            by_text.insert(text.to_string(), qid.to_string());
                        }
                        json!({
                            "question": text,
                            "header": q.get("header").and_then(Value::as_str).unwrap_or_default(),
                            "multiSelect": false,
                            "options": q
                                .get("options")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default(),
                        })
                    })
                    .collect();
                self.pending_questions.insert(
                    request_id.clone(),
                    PendingQuestion {
                        rpc_id: id.clone(),
                        by_text,
                    },
                );
                vec![SessionEvent::QuestionAsk {
                    request_id,
                    questions: questions_from_value(Some(&Value::Array(ui))),
                    subject: None,
                }]
            }
            "mcpServer/elicitation/request"
                if p.pointer("/_meta/codex_approval_kind")
                    .and_then(Value::as_str)
                    == Some("mcp_tool_call") =>
            {
                // codex numbers its requests from 0 in every process, so the turn keeps a relaunch's ids apart.
                let request_id = match p.get("turnId").and_then(Value::as_str) {
                    Some(turn) => format!("{turn}:{id}"),
                    None => id.to_string(),
                };
                self.pending_approvals
                    .insert(request_id.clone(), (id.clone(), ApprovalKind::McpToolCall));
                let field = |pointer: &str| p.pointer(pointer).and_then(Value::as_str);
                vec![SessionEvent::PermissionAsk {
                    request_id,
                    tool_use_id: None,
                    tool_name: format!(
                        "mcp__{}__{}",
                        field("/serverName").unwrap_or_default(),
                        field("/_meta/tool_name").unwrap_or_default(),
                    ),
                    input: p
                        .pointer("/_meta/tool_params")
                        .cloned()
                        .unwrap_or(json!({}))
                        .to_string(),
                    always_ask: false,
                }]
            }
            _ => Vec::new(),
        }
    }

    fn token_usage(&mut self, p: &Value) -> Vec<SessionEvent> {
        let usage = p.get("tokenUsage");
        let mut out = Vec::new();
        if !self.context_window_sent
            && let Some(w) = usage
                .and_then(|u| u.get("modelContextWindow"))
                .and_then(Value::as_u64)
                .filter(|w| *w > 0)
        {
            self.context_window_sent = true;
            out.push(SessionEvent::ContextWindow {
                tokens: w.min(u32::MAX as u64) as u32,
            });
        }
        if let Some(total) = usage.and_then(|u| u.get("total")).and_then(thread_total) {
            self.thread_tokens = Some(total);
        }
        if let Some(ctx) = usage
            .and_then(|u| u.get("last"))
            .and_then(|l| l.get("totalTokens"))
            .and_then(Value::as_u64)
        {
            out.push(SessionEvent::Usage {
                context_tokens: ctx.min(u32::MAX as u64) as u32,
                thread_tokens: self.thread_tokens,
            });
        }
        out
    }

    /// A sub-agent's own tool calls, under its spawn call, and the end of its turn.
    fn child_notification(&mut self, method: &str, p: &Value) -> Vec<SessionEvent> {
        let Some(thread) = p.get("threadId").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Some(parent) = self.children.get(thread).map(|c| c.call.clone()) else {
            return Vec::new();
        };
        let item = p.get("item").unwrap_or(&Value::Null);
        match method {
            // Its words are the run's result; claude's subagent text arrives under its call too.
            "item/completed"
                if item.get("type").and_then(Value::as_str) == Some("agentMessage") =>
            {
                let text = item.get("text").and_then(Value::as_str).unwrap_or_default();
                (!text.is_empty())
                    .then(|| SessionEvent::AssistantText {
                        text: text.to_string(),
                        parent_id: Some(parent),
                        injected: false,
                        auth_required: false,
                    })
                    .into_iter()
                    .collect()
            }
            "item/started" | "item/completed" => {
                if item.get("type").and_then(Value::as_str) == Some("webSearch")
                    && method == "item/started"
                {
                    return Vec::new();
                }
                let Some((id, name, input)) = tool_call(item) else {
                    return Vec::new();
                };
                let id = scoped(thread, &id);
                let used = self
                    .started_tools
                    .insert(id.clone())
                    .then(|| SessionEvent::ToolUse {
                        id: id.clone(),
                        name,
                        input: input.to_string(),
                        parent_id: Some(parent.clone()),
                    });
                let result = (method == "item/completed").then(|| {
                    let (content, is_error) = tool_result(item);
                    SessionEvent::ToolResult {
                        tool_use_id: id,
                        content,
                        is_error,
                        parent_id: Some(parent),
                    }
                });
                used.into_iter().chain(result).collect()
            }
            "turn/completed" => {
                let status = p.pointer("/turn/status").and_then(Value::as_str);
                self.child_ended(thread, status.unwrap_or("completed"))
            }
            _ => Vec::new(),
        }
    }

    /// Multi-agent v2 reports `subAgentActivity`; v1, `collabAgentToolCall`.
    fn sub_agent_item(&mut self, item: &Value) -> Vec<SessionEvent> {
        let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
        match text("type") {
            "subAgentActivity" => match text("kind") {
                "started" => {
                    let name = text("agentPath").rsplit('/').next().unwrap_or_default();
                    self.child_spawned(text("agentThreadId"), text("id"), name)
                }
                kind @ ("completed" | "interrupted") => {
                    self.child_ended(text("agentThreadId"), kind)
                }
                _ => Vec::new(),
            },
            "collabAgentToolCall" => {
                let spawned = (text("tool") == "spawnAgent")
                    .then(|| item.pointer("/receiverThreadIds/0").and_then(Value::as_str))
                    .flatten();
                let mut out = spawned.map_or_else(Vec::new, |thread| {
                    let prompt = text("prompt").trim().lines().next().unwrap_or_default();
                    self.child_spawned(thread, text("id"), prompt)
                });
                let mut ended: Vec<(&String, &str)> = item
                    .get("agentsStates")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter_map(|(thread, state)| Some((thread, state.get("status")?.as_str()?)))
                    .filter(|(_, status)| !matches!(*status, "pendingInit" | "running"))
                    .collect();
                ended.sort();
                out.extend(
                    ended
                        .into_iter()
                        .flat_map(|(thread, status)| self.child_ended(thread, status)),
                );
                out
            }
            _ => Vec::new(),
        }
    }

    /// Shaped as a backgrounded `Task` call, which the clients already read as a sub-agent.
    fn child_spawned(&mut self, thread: &str, call: &str, name: &str) -> Vec<SessionEvent> {
        if thread.is_empty() || call.is_empty() || self.children.contains_key(thread) {
            return Vec::new();
        }
        self.children.insert(
            thread.to_string(),
            ChildAgent {
                call: call.to_string(),
                running: true,
            },
        );
        vec![
            SessionEvent::ToolUse {
                id: call.to_string(),
                name: "Task".into(),
                input: json!({ "description": name, "run_in_background": true }).to_string(),
                parent_id: None,
            },
            SessionEvent::ToolResult {
                tool_use_id: call.to_string(),
                content: "Sub-agent started".into(),
                is_error: false,
                parent_id: None,
            },
        ]
    }

    fn child_ended(&mut self, thread: &str, status: &str) -> Vec<SessionEvent> {
        self.children
            .get_mut(thread)
            .filter(|c| c.running)
            .map(|child| {
                child.running = false;
                SessionEvent::BackgroundTaskUpdate {
                    task_id: thread.to_string(),
                    tool_use_id: Some(child.call.clone()),
                    status: status.to_string(),
                }
            })
            .into_iter()
            .collect()
    }

    /// The tool row an ask gates; a sub-agent's rows are scoped by its thread.
    fn gated_call(&self, p: &Value) -> Option<String> {
        let item = p.get("itemId").and_then(Value::as_str)?;
        let child = p
            .get("threadId")
            .and_then(Value::as_str)
            .filter(|t| self.children.contains_key(*t));
        Some(child.map_or_else(|| item.to_string(), |thread| scoped(thread, item)))
    }

    fn item_started(&mut self, item: &Value) -> Vec<SessionEvent> {
        if is_sub_agent(item) {
            return self.sub_agent_item(item);
        }
        // codex fills a web search's action in only on completion, and a tool's input is fixed once used.
        if item.get("type").and_then(Value::as_str) == Some("webSearch") {
            return Vec::new();
        }
        if item.get("type").and_then(Value::as_str) == Some("contextCompaction") {
            return vec![SessionEvent::Compacting { active: true }];
        }
        let Some((id, name, input)) = tool_call(item) else {
            return Vec::new();
        };
        if !self.started_tools.insert(id.clone()) {
            return Vec::new();
        }
        vec![SessionEvent::ToolUse {
            id,
            name,
            input: input.to_string(),
            parent_id: None,
        }]
    }

    fn item_completed(&mut self, item: &Value, turn_id: Option<&str>) -> Vec<SessionEvent> {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        match kind {
            "userMessage" => {
                self.user_turns += 1;
                let turn = turn_id.map(str::to_string);
                if turn.is_some() && turn == self.last_user_turn {
                    self.steered.push(self.user_turns);
                }
                self.last_user_turn = turn;
                for _ in 0..std::mem::take(&mut self.joining) {
                    self.user_turns += 1;
                    self.steered.push(self.user_turns);
                }
                // A steer's echo waits for this commit, so it lands where codex read it.
                item.get("clientId")
                    .and_then(Value::as_str)
                    .and_then(|client| self.take_steer(client))
                    .into_iter()
                    .collect()
            }
            "agentMessage" => vec![SessionEvent::AssistantText {
                text: item
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                parent_id: None,
                injected: false,
                auth_required: false,
            }],
            "reasoning" => {
                let text = join_strings(item.get("content"))
                    .filter(|s| !s.is_empty())
                    .or_else(|| join_strings(item.get("summary")))
                    .unwrap_or_default();
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![SessionEvent::Thinking {
                        text,
                        parent_id: None,
                    }]
                }
            }
            "plan" => proposed_plan(id, item),
            "subAgentActivity" | "collabAgentToolCall" => self.sub_agent_item(item),
            "contextCompaction" => vec![SessionEvent::CompactBoundary {
                trigger: "auto".into(),
                pre_tokens: None,
            }],
            _ => {
                let Some((tool_id, name, input)) = tool_call(item) else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                if self.started_tools.insert(tool_id.clone()) {
                    out.push(SessionEvent::ToolUse {
                        id: tool_id.clone(),
                        name,
                        input: input.to_string(),
                        parent_id: None,
                    });
                }
                let (content, is_error) = tool_result(item);
                out.push(SessionEvent::ToolResult {
                    tool_use_id: if tool_id.is_empty() { id } else { tool_id },
                    content,
                    is_error,
                    parent_id: None,
                });
                out
            }
        }
    }
}

/// Uncached input plus output: `inputTokens` also counts the cached context re-read each call.
fn thread_total(total: &Value) -> Option<u32> {
    let field = |key: &str| total.get(key).and_then(Value::as_u64);
    let tokens = field("inputTokens")?
        .saturating_sub(field("cachedInputTokens").unwrap_or(0))
        .saturating_add(field("outputTokens").unwrap_or(0));
    Some(tokens.min(u32::MAX as u64) as u32)
}

fn scoped(thread: &str, item: &str) -> String {
    format!("{thread}:{item}")
}

fn approval_request_id(p: &Value, rpc_id: &Value) -> String {
    if let Some(approval) = p.get("approvalId").and_then(Value::as_str) {
        return approval.to_string();
    }
    let item = p.get("itemId").and_then(Value::as_str);
    let thread = p.get("threadId").and_then(Value::as_str);
    match (thread, item) {
        // Item ids are per-thread counters; scope them so parallel sub-agent
        // approvals cannot collide in pending_approvals.
        (Some(thread), Some(item)) => format!("{thread}:{item}"),
        (None, Some(item)) => item.to_string(),
        _ => rpc_id.to_string(),
    }
}

/// Once per method per process: codex sends many kinds the app ignores.
fn note_unhandled(method: &str) {
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !seen.iter().any(|m| m == method) {
        seen.push(method.to_string());
        tracing::debug!("codex notification {method} is not handled");
    }
}

/// `"unauthorized"`, or an HTTP variant such as `{responseStreamConnectionFailed:{httpStatusCode:401}}`.
fn is_auth_failure(error: &Value) -> bool {
    match error.get("codexErrorInfo") {
        Some(Value::String(tag)) => tag == "unauthorized",
        Some(Value::Object(variants)) => variants
            .values()
            .any(|v| v.get("httpStatusCode").and_then(Value::as_u64) == Some(401)),
        _ => false,
    }
}

fn error_text(p: &Value) -> Option<String> {
    if p.get("willRetry").and_then(Value::as_bool) == Some(true) {
        let message = p
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("no message");
        tracing::debug!("codex error it will retry: {message}");
        return None;
    }
    Some(
        p.get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Codex reported an error")
            .to_string(),
    )
}

pub fn approval_reply(kind: &ApprovalKind, allow: bool, message: Option<&str>) -> Value {
    match kind {
        ApprovalKind::CommandExecution | ApprovalKind::FileChange => {
            json!({ "decision": if allow { "accept" } else { "decline" } })
        }
        ApprovalKind::Permissions { requested } => {
            json!({
                "permissions": if allow { requested.clone() } else { json!({}) },
                "scope": "turn",
            })
        }
        ApprovalKind::McpToolCall => {
            if allow {
                json!({ "action": "accept", "content": {} })
            } else {
                json!({ "action": "decline" })
            }
        }
        ApprovalKind::Legacy => {
            if allow {
                json!({ "decision": "approved" })
            } else {
                json!({ "decision": { "denied": { "rejection": message.unwrap_or("Denied by the user") } } })
            }
        }
    }
}

pub fn question_reply(pending: &PendingQuestion, answers: &Value) -> Value {
    let mut out = Map::new();
    if let Some(obj) = answers.as_object() {
        for (text, chosen) in obj {
            let Some(qid) = pending.by_text.get(text) else {
                continue;
            };
            let labels: Vec<String> = chosen
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default();
            out.insert(qid.clone(), json!({ "answers": labels }));
        }
    }
    json!({ "answers": Value::Object(out) })
}

pub(crate) fn plan_events(p: &Value) -> Vec<SessionEvent> {
    let steps = p
        .get("plan")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if steps.is_empty() {
        return Vec::new();
    }
    let todos: Vec<Value> = steps
        .iter()
        .map(|s| {
            json!({
                "content": s.get("step").and_then(Value::as_str).unwrap_or_default(),
                "status": match s.get("status").and_then(Value::as_str).unwrap_or("pending") {
                    "inProgress" => "in_progress",
                    other => other,
                },
            })
        })
        .collect();
    let id = format!(
        "plan-{}",
        p.get("turnId").and_then(Value::as_str).unwrap_or("turn")
    );
    vec![
        SessionEvent::ToolUse {
            id: id.clone(),
            name: "TodoWrite".into(),
            input: json!({ "todos": todos }).to_string(),
            parent_id: None,
        },
        SessionEvent::ToolResult {
            tool_use_id: id,
            content: "Plan updated".into(),
            is_error: false,
            parent_id: None,
        },
    ]
}

// Plan mode's proposed plan, as a tool call the way `update_plan` becomes TodoWrite, so it persists and replays.
fn proposed_plan(id: String, item: &Value) -> Vec<SessionEvent> {
    let text = item.get("text").and_then(Value::as_str).unwrap_or_default();
    if text.trim().is_empty() {
        return Vec::new();
    }
    vec![
        SessionEvent::ToolUse {
            id: id.clone(),
            name: "ProposedPlan".into(),
            input: json!({ "plan": text }).to_string(),
            parent_id: None,
        },
        SessionEvent::ToolResult {
            tool_use_id: id,
            content: "Plan proposed".into(),
            is_error: false,
            parent_id: None,
        },
    ]
}

fn is_sub_agent(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("subAgentActivity" | "collabAgentToolCall")
    )
}

fn tool_call(item: &Value) -> Option<(String, String, Value)> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => Some((
            id,
            "Bash".into(),
            json!({
                "command": item.get("command").and_then(Value::as_str).unwrap_or_default(),
                "cwd": item.get("cwd").cloned().unwrap_or(Value::Null),
            }),
        )),
        "fileChange" => {
            let changes = item.get("changes").and_then(Value::as_array)?;
            Some(file_change_tool(id, changes))
        }
        "mcpToolCall" => {
            let server = item
                .get("server")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or_default();
            Some((
                id,
                format!("mcp__{server}__{tool}"),
                item.get("arguments").cloned().unwrap_or(json!({})),
            ))
        }
        "dynamicToolCall" => Some((
            id,
            item.get("tool")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string(),
            item.get("arguments").cloned().unwrap_or(json!({})),
        )),
        "webSearch" => Some(web_search_tool(id, item)),
        "imageView" => Some((
            id,
            "Read".into(),
            json!({ "file_path": item.get("path").cloned().unwrap_or(Value::Null) }),
        )),
        _ => None,
    }
}

fn web_search_tool(id: String, item: &Value) -> (String, String, Value) {
    let action = item.get("action");
    let field = |key: &str| {
        action
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    match (field("url"), field("pattern")) {
        (Some(url), Some(pattern)) => (
            id,
            "WebSearch".into(),
            json!({ "query": format!("'{pattern}' in {url}") }),
        ),
        (Some(url), None) => (id, "WebFetch".into(), json!({ "url": url })),
        _ => {
            let queries = action
                .and_then(|a| a.get("queries"))
                .and_then(Value::as_array)
                .map(|qs| {
                    qs.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|q| !q.is_empty());
            let query = field("query")
                .map(str::to_string)
                .or(queries)
                .or_else(|| {
                    item.get("query")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_default();
            (id, "WebSearch".into(), json!({ "query": query }))
        }
    }
}

fn file_change_tool(id: String, changes: &[Value]) -> (String, String, Value) {
    let path_of = |c: &Value| {
        c.get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let first_path = changes.first().map(path_of).unwrap_or_default();

    if changes.len() == 1 {
        let c = &changes[0];
        let diff = c.get("diff").and_then(Value::as_str).unwrap_or_default();
        let (old, new) = split_unified_diff(diff);
        let kind = c
            .get("kind")
            .and_then(|k| k.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("update");
        if kind == "add" {
            return (
                id,
                "Write".into(),
                json!({ "file_path": first_path, "content": new }),
            );
        }
        return (
            id,
            "Edit".into(),
            json!({ "file_path": first_path, "old_string": old, "new_string": new }),
        );
    }

    let edits: Vec<Value> = changes
        .iter()
        .map(|c| {
            let (old, new) =
                split_unified_diff(c.get("diff").and_then(Value::as_str).unwrap_or_default());
            json!({ "file_path": path_of(c), "old_string": old, "new_string": new })
        })
        .collect();
    (
        id,
        "MultiEdit".into(),
        json!({ "file_path": first_path, "edits": edits }),
    )
}

fn split_unified_diff(diff: &str) -> (String, String) {
    let mut old = String::new();
    let mut new = String::new();
    let hunked = diff.lines().any(|l| l.starts_with("@@"));
    let body = diff.lines().skip_while(|l| hunked && !l.starts_with("@@"));
    for line in body {
        if line.starts_with("@@") {
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => {
                new.push_str(&line[1..]);
                new.push('\n');
            }
            Some(b'-') => {
                old.push_str(&line[1..]);
                old.push('\n');
            }
            _ => {
                let body = line.trim_prefix(' ');
                old.push_str(body);
                old.push('\n');
                new.push_str(body);
                new.push('\n');
            }
        }
    }
    (old, new)
}

fn tool_result(item: &Value) -> (String, bool) {
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let failed = matches!(status, "failed" | "declined");
    match item.get("type").and_then(Value::as_str).unwrap_or_default() {
        "commandExecution" => {
            let out = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let code = item.get("exitCode").and_then(Value::as_i64);
            if code == Some(1) && out.is_empty() && only_searches(item) {
                return ("No matches found".to_string(), false);
            }
            let is_error = failed || code.is_some_and(|c| c != 0);
            // Claude's Bash leads a failed result with the same line.
            let text = match code.filter(|_| is_error) {
                Some(c) if out.is_empty() => format!("Exit code {c}"),
                Some(c) => format!("Exit code {c}\n{out}"),
                None if out.is_empty() && is_error => "command failed".to_string(),
                None => out,
            };
            (text, is_error)
        }
        "fileChange" => {
            let n = item
                .get("changes")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let text = if failed {
                "patch not applied".to_string()
            } else {
                format!("{n} file{} changed", if n == 1 { "" } else { "s" })
            };
            (text, failed)
        }
        "mcpToolCall" => {
            if let Some(err) = item
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
            {
                return (err.to_string(), true);
            }
            (value_to_text(item.get("result")), failed)
        }
        _ => (value_to_text(item.get("result")), failed),
    }
}

fn only_searches(item: &Value) -> bool {
    item.get("commandActions")
        .and_then(Value::as_array)
        .is_some_and(|actions| {
            !actions.is_empty()
                && actions
                    .iter()
                    .all(|a| a.get("type").and_then(Value::as_str) == Some("search"))
        })
}

fn value_to_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn join_strings(v: Option<&Value>) -> Option<String> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
    )
}

fn join_argv(v: Option<&Value>) -> String {
    match v.and_then(Value::as_array) {
        Some(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        None => String::new(),
    }
}
