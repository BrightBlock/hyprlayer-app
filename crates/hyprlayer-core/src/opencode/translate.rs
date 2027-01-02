//! OpenCode 2's `/api/event` payloads, and the stored messages a read-back replays, as
//! `SessionEvent`s. Everything here is idempotent per text part and tool call, so an event a
//! read-back already showed is not shown again when it arrives late.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::claude::SessionEvent;
use crate::models::session::{Question, QuestionAnswers, QuestionOption};

#[derive(Clone, Debug)]
pub(crate) struct OcEvent {
    pub id: String,
    pub seq: Option<u64>,
    pub kind: String,
    pub data: Value,
}

impl OcEvent {
    /// The session an event belongs to; a form names it inside the form.
    pub fn session(&self) -> Option<&str> {
        self.data
            .get("sessionID")
            .or_else(|| self.data.pointer("/form/sessionID"))
            .and_then(Value::as_str)
    }

    pub fn str(&self, key: &str) -> &str {
        self.data
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

/// One SSE record; `: heartbeat` comments carry no data and yield nothing.
pub(crate) fn parse_sse_record(record: &str) -> Option<OcEvent> {
    let mut data = String::new();
    for line in record.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.trim_start());
        }
    }
    if data.is_empty() {
        return None;
    }
    let mut v: Value = serde_json::from_str(&data).ok()?;
    let kind = v.get("type")?.as_str()?.to_string();
    let id = v.get("id").and_then(Value::as_str).unwrap_or_default();
    Some(OcEvent {
        id: id.to_string(),
        seq: v.pointer("/durable/seq").and_then(Value::as_u64),
        kind,
        data: v.get_mut("data").map(Value::take).unwrap_or(Value::Null),
    })
}

/// How an execution ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Succeeded,
    Failed,
    Interrupted,
}

impl Outcome {
    pub fn of(kind: &str) -> Option<Self> {
        match kind {
            "session.execution.succeeded" => Some(Self::Succeeded),
            "session.execution.failed" => Some(Self::Failed),
            "session.execution.interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    /// The `outcome` of a stored `idle` message.
    pub fn of_idle(message: &Value) -> Self {
        match message.get("outcome").and_then(Value::as_str) {
            Some("failed") => Self::Failed,
            Some("interrupted") => Self::Interrupted,
            _ => Self::Succeeded,
        }
    }

    pub fn status(self) -> &'static str {
        match self {
            Self::Succeeded => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

struct OpenText {
    message: String,
    key: String,
    written: String,
    read_back: bool,
    thinking: Option<String>,
    ended: bool,
}

#[derive(Default)]
pub(crate) struct Translator {
    tool_names: HashMap<String, String>,
    shown: HashSet<String>,
    open: Option<OpenText>,
    thinking: Option<String>,
    logged_so_far: HashMap<String, String>,
    // WHY: a background subagent goes by its session, a background command by its shell.
    tasks: HashMap<String, String>,
    pub cost_total: f64,
    pub context_tokens: Option<u32>,
    planning: bool,
}

impl Translator {
    /// The session's own content events: steps, text, reasoning, tools, usage, and a background
    /// subagent's result.
    pub fn content(&mut self, ev: &OcEvent) -> Vec<SessionEvent> {
        let d = &ev.data;
        let message = ev.str("assistantMessageID");
        let ordinal = d.get("ordinal").and_then(Value::as_u64).unwrap_or(0);
        match ev.kind.as_str() {
            "session.step.started" => {
                self.thinking = None;
                self.agent(ev.str("agent"))
            }
            "session.reasoning.started" => {
                self.thinking =
                    Some(thought_key(message, ordinal)).filter(|key| !self.shown.contains(key));
                Vec::new()
            }
            "session.text.started" => {
                let key = text_key(message, ordinal);
                let held = self.close_held(|_| true);
                if !self.shown.contains(&key) && !self.logged_so_far.contains_key(&key) {
                    self.open = Some(OpenText {
                        message: message.to_string(),
                        key,
                        written: String::new(),
                        read_back: false,
                        thinking: self.thinking.clone(),
                        ended: false,
                    });
                }
                held
            }
            "session.text.delta" => {
                let delta = ev.str("delta");
                let key = text_key(message, ordinal);
                let Some(open) = (self.open.as_mut()).filter(|t| t.key == key && !delta.is_empty())
                else {
                    return Vec::new();
                };
                // WHY: a delta after a read-back may already be in the text it read.
                if !open.read_back {
                    open.written.push_str(delta);
                }
                vec![SessionEvent::PartialText {
                    text: delta.to_string(),
                    parent_id: None,
                }]
            }
            "session.text.ended" => {
                let key = text_key(message, ordinal);
                let thinking = &self.thinking;
                // WHY: OpenCode closes a cut reply before the thinking that led to it.
                let held = (self.open.as_mut())
                    .filter(|t| t.key == key && t.thinking.is_some() && t.thinking == *thinking);
                match held {
                    Some(open) => {
                        open.written = ev.str("text").to_string();
                        open.ended = true;
                        Vec::new()
                    }
                    None => self.text(&key, ev.str("text")),
                }
            }
            "session.reasoning.ended" => {
                let key = thought_key(message, ordinal);
                self.thinking.take_if(|open| *open == key);
                let mut out = self.reasoning(&key, ev.str("text"));
                out.extend(self.close_held(|open| open.thinking.as_ref() == Some(&key)));
                out
            }
            "session.tool.input.started" => {
                self.tool_names
                    .insert(ev.str("id").to_string(), ev.str("name").to_string());
                Vec::new()
            }
            "session.tool.called" => {
                let id = ev.str("id");
                let name = self.tool_names.get(id).cloned().unwrap_or_default();
                let mut out = if self.shown.contains(&call_key(id)) {
                    Vec::new()
                } else {
                    self.text_before_call(message)
                };
                out.extend(self.tool_use(id, &name, d.get("input").cloned().unwrap_or(json!({}))));
                out
            }
            "session.tool.progress" => {
                self.note_task(ev.str("id"), d.get("metadata"));
                Vec::new()
            }
            "session.tool.success" => {
                self.note_task(ev.str("id"), d.get("metadata"));
                self.tool_result(ev.str("id"), content_text(d.get("content")), false)
            }
            "session.tool.failed" => {
                let error = d.pointer("/error/message").and_then(Value::as_str);
                let mut text = error.unwrap_or("the tool failed").to_string();
                let more = content_text(d.get("content"));
                if !more.is_empty() {
                    text = format!("{text}\n{more}");
                }
                self.tool_result(ev.str("id"), text, true)
            }
            "session.step.streamed" | "session.step.failed" => self.close_text(Some(message)),
            "session.step.ended" => {
                let mut out = self.close_text(Some(message));
                out.extend(self.usage(d.get("cost"), d.get("tokens")));
                out
            }
            "session.compaction.started" => vec![SessionEvent::Compacting { active: true }],
            "session.compaction.ended" => vec![SessionEvent::CompactBoundary {
                trigger: ev.str("reason").to_string(),
                pre_tokens: None,
            }],
            "session.compaction.failed" => vec![SessionEvent::Compacting { active: false }],
            "session.inbox.enqueued" => self.background_result(d.get("item")),
            _ => Vec::new(),
        }
    }

    /// A subagent session's tool calls, under the call that launched it.
    pub fn child(&mut self, session: &str, ev: &OcEvent) -> Vec<SessionEvent> {
        let tool = matches!(
            ev.kind.as_str(),
            "session.tool.input.started"
                | "session.tool.called"
                | "session.tool.success"
                | "session.tool.failed"
        );
        let Some(launch) = self.tasks.get(session).filter(|_| tool).cloned() else {
            return Vec::new();
        };
        let mut out = self.child_question(ev).unwrap_or_else(|| self.content(ev));
        for event in &mut out {
            if let SessionEvent::ToolUse { parent_id, .. }
            | SessionEvent::ToolResult { parent_id, .. } = event
            {
                *parent_id = Some(launch.clone());
            }
        }
        out
    }

    /// A subagent's question keeps its call, which is all that ties the form to the subagent.
    fn child_question(&mut self, ev: &OcEvent) -> Option<Vec<SessionEvent>> {
        let id = ev.str("id");
        self.tool_names.get(id).filter(|name| *name == "question")?;
        let key = match ev.kind.as_str() {
            "session.tool.called" => call_key(id),
            "session.tool.success" | "session.tool.failed" => format!("o:{id}"),
            _ => return None,
        };
        if !self.shown.insert(key) {
            return Some(Vec::new());
        }
        let event = match ev.kind.as_str() {
            "session.tool.called" => SessionEvent::ToolUse {
                id: id.to_string(),
                name: "AskUserQuestion".into(),
                input: ev
                    .data
                    .get("input")
                    .cloned()
                    .unwrap_or(json!({}))
                    .to_string(),
                parent_id: None,
            },
            kind => SessionEvent::ToolResult {
                tool_use_id: id.to_string(),
                content: content_text(ev.data.get("content")),
                is_error: kind == "session.tool.failed",
                parent_id: None,
            },
        };
        Some(vec![event])
    }

    /// A stored assistant message, as a read-back after a gap in the stream sees it.
    pub fn replay(&mut self, message: &Value) -> Vec<SessionEvent> {
        let id = message
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut out = self.agent(
            message
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        out.extend(self.close_text(None));
        self.thinking = None;
        let streamed = ["/time/streamed", "/time/completed"]
            .iter()
            .any(|at| message.pointer(at).is_some());
        let (mut texts, mut thoughts) = (0, 0);
        let items = message
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (at, item) in items.iter().enumerate() {
            let text = item.get("text").and_then(Value::as_str).unwrap_or_default();
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let key = text_key(id, texts);
                    texts += 1;
                    if streamed {
                        out.extend(self.text(&key, text));
                    } else if !items[at + 1..].iter().all(input_streams) {
                        out.extend(self.text_so_far(&key, text));
                    } else if !self.shown.contains(&key) {
                        // WHY: OpenCode 2.6 stores a text while it streams, and nothing on it says whether it ended.
                        self.open = Some(OpenText {
                            message: id.to_string(),
                            key,
                            written: text.to_string(),
                            read_back: true,
                            thinking: self.thinking.clone(),
                            ended: false,
                        });
                    }
                }
                Some("reasoning") => {
                    let key = thought_key(id, thoughts);
                    thoughts += 1;
                    out.extend(self.reasoning(&key, text));
                    self.thinking = (!streamed && text.is_empty()).then_some(key);
                }
                Some("tool") => {
                    let call = item.get("id").and_then(Value::as_str).unwrap_or_default();
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    self.tool_names.insert(call.to_string(), name.to_string());
                    let state = item.get("state").unwrap_or(&Value::Null);
                    // WHY: its input is still being written; the call follows as an event.
                    if input_streams(item) {
                        continue;
                    }
                    let input = state.get("input").cloned().unwrap_or(json!({}));
                    out.extend(self.tool_use(call, name, input));
                    self.note_task(call, state.get("metadata"));
                    match state.get("status").and_then(Value::as_str) {
                        Some("completed") => out.extend(self.tool_result(
                            call,
                            content_text(state.get("content")),
                            false,
                        )),
                        Some("error") => {
                            let error = state.pointer("/error/message").and_then(Value::as_str);
                            let text = error.unwrap_or("the tool failed").to_string();
                            out.extend(self.tool_result(call, text, true));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn forget_open_text(&mut self) {
        self.open = None;
        self.thinking = None;
    }

    fn close_held(&mut self, which: impl Fn(&OpenText) -> bool) -> Vec<SessionEvent> {
        self.open
            .take_if(|open| open.ended && which(open))
            .map(|open| self.text(&open.key, &open.written))
            .unwrap_or_default()
    }

    pub fn close_text(&mut self, step: Option<&str>) -> Vec<SessionEvent> {
        self.open
            .take_if(|open| step.is_none_or(|step| open.message == step))
            .map(|open| self.text(&open.key, &open.written))
            .unwrap_or_default()
    }

    pub fn ended_as(&self, status: &str) -> SessionEvent {
        SessionEvent::TurnDone {
            cost_usd: Some(self.cost_total),
            num_turns: None,
            context_tokens: self.context_tokens,
            turn_status: Some(status.into()),
            thread_tokens: None,
            cut_by: None,
        }
    }

    /// Every step names the agent answering it; `plan` is OpenCode's plan mode.
    fn agent(&mut self, agent: &str) -> Vec<SessionEvent> {
        if agent.is_empty() {
            return Vec::new();
        }
        let planning = agent == "plan";
        if planning == self.planning {
            return Vec::new();
        }
        self.planning = planning;
        vec![SessionEvent::PlanModeChanged { active: planning }]
    }

    // WHY: OpenCode reports a call just before it closes the text announcing it, and stores the text first.
    fn text_before_call(&mut self, message: &str) -> Vec<SessionEvent> {
        (self.open.as_ref())
            .filter(|open| open.message == message)
            .map(|open| (open.key.clone(), open.written.clone()))
            .map(|(key, written)| self.text_so_far(&key, &written))
            .unwrap_or_default()
    }

    fn text_so_far(&mut self, key: &str, text: &str) -> Vec<SessionEvent> {
        if self.shown.contains(key) {
            return Vec::new();
        }
        let logged = self.logged_so_far.get(key).map_or("", String::as_str);
        let rest = unlogged(logged, text).to_string();
        if !rest.is_empty() {
            self.logged_so_far.insert(key.to_string(), text.to_string());
        }
        assistant_text(rest)
    }

    fn text(&mut self, key: &str, text: &str) -> Vec<SessionEvent> {
        self.open.take_if(|open| open.key == key);
        let rest = self.text_so_far(key, text);
        if !text.is_empty() {
            self.logged_so_far.remove(key);
            self.shown.insert(key.to_string());
        }
        rest
    }

    fn reasoning(&mut self, key: &str, text: &str) -> Vec<SessionEvent> {
        if text.is_empty() || !self.shown.insert(key.to_string()) {
            return Vec::new();
        }
        vec![SessionEvent::Thinking {
            text: text.to_string(),
            parent_id: None,
        }]
    }

    /// A question tool's ask is the form; its call is not shown as a tool.
    fn tool_use(&mut self, id: &str, name: &str, input: Value) -> Vec<SessionEvent> {
        if id.is_empty() || name == "question" || !self.shown.insert(call_key(id)) {
            return Vec::new();
        }
        let (name, input) = normalize_tool(name, input);
        vec![SessionEvent::ToolUse {
            id: id.to_string(),
            name,
            input: input.to_string(),
            parent_id: None,
        }]
    }

    fn tool_result(&mut self, id: &str, content: String, is_error: bool) -> Vec<SessionEvent> {
        let question = self.tool_names.get(id).is_some_and(|n| n == "question");
        if id.is_empty() || question || !self.shown.insert(format!("o:{id}")) {
            return Vec::new();
        }
        let shell = self
            .tool_names
            .get(id)
            .filter(|name| *name == "shell")
            .and_then(|_| background_shell(&content));
        if let Some(shell) = &shell {
            self.tasks.insert(shell.clone(), id.to_string());
        }
        let moved = shell.map(|task_id| SessionEvent::BackgroundTaskUpdate {
            task_id,
            tool_use_id: Some(id.to_string()),
            status: "running".into(),
        });
        [SessionEvent::ToolResult {
            tool_use_id: id.to_string(),
            content,
            is_error,
            parent_id: None,
        }]
        .into_iter()
        .chain(moved)
        .collect()
    }

    fn note_task(&mut self, call: &str, metadata: Option<&Value>) {
        let child = metadata
            .and_then(|m| m.get("sessionID"))
            .and_then(Value::as_str);
        if let (Some(child), false) = (child, call.is_empty()) {
            self.tasks.insert(child.to_string(), call.to_string());
        }
    }

    fn usage(&mut self, cost: Option<&Value>, tokens: Option<&Value>) -> Vec<SessionEvent> {
        self.cost_total += cost.and_then(Value::as_f64).unwrap_or(0.0);
        let Some(tokens) = tokens else {
            return Vec::new();
        };
        let n = |path: &str| tokens.pointer(path).and_then(Value::as_f64).unwrap_or(0.0);
        let total =
            n("/input") + n("/output") + n("/reasoning") + n("/cache/read") + n("/cache/write");
        let context_tokens = total.min(u32::MAX as f64) as u32;
        self.context_tokens = Some(context_tokens);
        vec![SessionEvent::Usage {
            context_tokens,
            thread_tokens: None,
        }]
    }

    // WHY: OpenCode reports the end of background work to the inbox, as
    // `<background-result kind="subagent" sessionID="…" state="…">` or `kind="shell" id="…"`.
    fn background_result(&mut self, item: Option<&Value>) -> Vec<SessionEvent> {
        let Some(item) =
            item.filter(|i| i.get("type").and_then(Value::as_str) == Some("synthetic"))
        else {
            return Vec::new();
        };
        let text = item
            .pointer("/payload/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(head) = text
            .strip_prefix("<background-result")
            .and_then(|rest| rest.split('>').next())
        else {
            return Vec::new();
        };
        let agent = attribute(head, "sessionID");
        let Some(child) = agent.or_else(|| attribute(head, "id")) else {
            return Vec::new();
        };
        let status = attribute(head, "state").unwrap_or("completed");
        let launch = self.tasks.get(child).cloned();
        let result = text
            .split_once('>')
            .map(|(_, body)| {
                body.trim_end()
                    .trim_end_matches("</background-result>")
                    .trim()
            })
            .filter(|body| !body.is_empty() && launch.is_some() && agent.is_some())
            .map(|body| SessionEvent::AssistantText {
                text: body.to_string(),
                parent_id: launch.clone(),
                injected: false,
                auth_required: false,
            });
        result
            .into_iter()
            .chain([SessionEvent::BackgroundTaskUpdate {
                task_id: child.to_string(),
                tool_use_id: launch,
                status: status.to_string(),
            }])
            .collect()
    }
}

fn background_shell(result: &str) -> Option<String> {
    let rest = result.strip_prefix("Command moved to the background (shell ID: ")?;
    rest.split(')').next().map(str::to_string)
}

fn assistant_text(text: String) -> Vec<SessionEvent> {
    if text.is_empty() {
        return Vec::new();
    }
    vec![SessionEvent::AssistantText {
        text,
        parent_id: None,
        injected: false,
        auth_required: false,
    }]
}

fn unlogged<'a>(logged: &str, text: &'a str) -> &'a str {
    match text.strip_prefix(logged) {
        Some(rest) => rest,
        None if logged.starts_with(text) => "",
        None => text,
    }
}

fn input_streams(item: &Value) -> bool {
    item.pointer("/state/status").and_then(Value::as_str) == Some("streaming")
}

fn call_key(id: &str) -> String {
    format!("u:{id}")
}

fn thought_key(message: &str, ordinal: u64) -> String {
    format!("r:{message}:{ordinal}")
}

fn text_key(message: &str, ordinal: u64) -> String {
    format!("t:{message}:{ordinal}")
}

fn attribute<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let start = head.find(&format!("{name}=\""))? + name.len() + 2;
    let len = head[start..].find('"')?;
    Some(&head[start..start + len])
}

fn content_text(content: Option<&Value>) -> String {
    content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => item.get("text").and_then(Value::as_str).map(str::to_string),
            Some("file") => (item.get("uri").and_then(Value::as_str))
                .filter(|uri| !uri.starts_with("data:"))
                .map(str::to_string),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// OpenCode 2's tool names and input fields in the Claude vocabulary the transcript renders.
pub fn normalize_tool(tool: &str, mut input: Value) -> (String, Value) {
    fn rename(input: &mut Value, from: &str, to: &str) {
        if let Some(obj) = input.as_object_mut()
            && let Some(v) = obj.remove(from)
        {
            obj.insert(to.to_string(), v);
        }
    }
    let name = match tool {
        "read" => {
            rename(&mut input, "path", "file_path");
            "Read"
        }
        "write" => {
            rename(&mut input, "path", "file_path");
            "Write"
        }
        "edit" => {
            rename(&mut input, "path", "file_path");
            rename(&mut input, "oldString", "old_string");
            rename(&mut input, "newString", "new_string");
            "Edit"
        }
        "shell" => "Bash",
        "grep" => "Grep",
        "glob" => "Glob",
        "webfetch" => "WebFetch",
        "todowrite" => "TodoWrite",
        // OpenCode 2 runs a subagent in the background and reports its result to the parent's
        // inbox, as a backgrounded Claude agent does.
        "subagent" => {
            rename(&mut input, "agent", "subagent_type");
            if let Some(obj) = input.as_object_mut() {
                obj.insert("run_in_background".into(), Value::Bool(true));
            }
            "Task"
        }
        _ => return (tool.to_string(), input),
    };
    (name.to_string(), input)
}

pub(crate) fn permission_calls(data: &Value) -> Vec<(String, Value)> {
    let action = data
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .unwrap_or("tool");
    let resources: Vec<&str> = data
        .get("resources")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if action == "shell" {
        return vec![("Bash".into(), json!({ "command": resources.join("\n") }))];
    }
    let items: &[&str] = if resources.is_empty() {
        &[""]
    } else {
        &resources
    };
    items
        .iter()
        .flat_map(|res| action_calls(action, res))
        .collect()
}

fn action_calls(action: &str, res: &str) -> Vec<(String, Value)> {
    match action {
        "edit" => ["Edit", "Write", "MultiEdit", "NotebookEdit"]
            .into_iter()
            .map(|tool| (tool.into(), json!({ "file_path": res })))
            .collect(),
        "read" => vec![("Read".into(), json!({ "file_path": res }))],
        "write" => vec![("Write".into(), json!({ "file_path": res }))],
        "grep" => vec![("Grep".into(), json!({ "pattern": res }))],
        "glob" => vec![("Glob".into(), json!({ "pattern": res }))],
        "webfetch" => vec![("WebFetch".into(), json!({ "url": res }))],
        "skill" => vec![("Skill".into(), json!({ "skill": res }))],
        "subagent" | "task" | "agent" => vec![("Agent".into(), json!({ "subagent_type": res }))],
        _ => vec![normalize_tool(action, json!({}))],
    }
}

/// A permission ask as the tool call it holds, named and shaped as that call's own row.
pub(crate) fn permission_ask(data: &Value, always_ask: bool) -> SessionEvent {
    let action = data
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .unwrap_or("tool");
    let resources: Vec<&str> = data
        .get("resources")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let first = resources.first().copied().unwrap_or_default();
    // The ask carries the action's resources, not the call's input, so rebuild the input
    // the tool's own row shows.
    let input = match action {
        "shell" => json!({ "command": resources.join("\n") }),
        "read" | "write" | "edit" => json!({ "path": first }),
        "grep" | "glob" => json!({ "pattern": first }),
        "webfetch" => json!({ "url": first }),
        _ => json!({ "patterns": resources }),
    };
    let (tool_name, input) = normalize_tool(action, input);
    let source = data.get("source");
    let tool_use_id = source
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("tool"))
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    SessionEvent::PermissionAsk {
        request_id: data
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        tool_use_id,
        tool_name,
        input: input.to_string(),
        always_ask,
    }
}

/// A form's field as the question the composer asks: its description when it has one.
fn field_question(field: &Value) -> String {
    let get = |key| {
        field
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    get("description")
        .or_else(|| get("title"))
        .or_else(|| get("key"))
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn form_ask(form: &Value) -> SessionEvent {
    let questions = form_fields(form)
        .iter()
        .map(|field| {
            let title = field
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let question = field_question(field);
            Question {
                header: if title == question {
                    String::new()
                } else {
                    title.to_string()
                },
                question,
                multi_select: field.get("type").and_then(Value::as_str) == Some("multiselect"),
                options: field
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|option| {
                        Some(QuestionOption {
                            label: option.get("label").and_then(Value::as_str)?.to_string(),
                            description: option
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        })
                    })
                    .collect(),
            }
        })
        .collect();
    SessionEvent::QuestionAsk {
        request_id: form
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        questions,
        subject: None,
    }
}

pub(crate) fn form_fields(form: &Value) -> Vec<Value> {
    form.get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The composer's answers, keyed by question text, as the form's `answer`: an option's label
/// becomes its value, a multiselect's `, `-joined labels a list.
pub(crate) fn form_answer(fields: &[Value], answers: &QuestionAnswers) -> Value {
    let mut answer = serde_json::Map::new();
    for field in fields {
        let Some(key) = field.get("key").and_then(Value::as_str) else {
            continue;
        };
        let Some(given) = answers
            .get(&field_question(field))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let value_of = |label: &str| {
            field
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|o| o.get("label").and_then(Value::as_str) == Some(label))
                .and_then(|o| o.get("value").and_then(Value::as_str))
                .unwrap_or(label)
                .to_string()
        };
        let value = match field.get("type").and_then(Value::as_str) {
            Some("multiselect") => json!(given.split(", ").map(value_of).collect::<Vec<_>>()),
            Some("boolean") => json!(matches!(
                given.to_ascii_lowercase().as_str(),
                "yes" | "true"
            )),
            Some("number" | "integer") => given
                .parse::<f64>()
                .map_or_else(|_| json!(given), |n| json!(n)),
            _ => json!(value_of(given)),
        };
        answer.insert(key.to_string(), value);
    }
    Value::Object(answer)
}

/// The transcript line for an execution that failed; a rejected key asks the user to sign in.
pub(crate) fn failure_text(error: Option<&Value>) -> SessionEvent {
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("OpenCode reported an error");
    let kind = error
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let status = error.and_then(|e| e.get("status")).and_then(Value::as_u64);
    SessionEvent::AssistantText {
        text: format!("⚠ OpenCode error: {message}"),
        parent_id: None,
        injected: false,
        auth_required: status == Some(401) || kind.contains("auth"),
    }
}
