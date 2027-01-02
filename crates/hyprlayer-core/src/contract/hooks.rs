use std::path::Path;
use std::time::Duration;

use hyprlayer_models::{
    ActionCount, AgentSignal, AgentStatusReport, Harness, PermissionDecision, TOOL_TARGET_CHARS,
};
use serde_json::Value;

use crate::contract::files::join_under;
use crate::tool_actions::{Call, Naming, classify_terminal};

pub const HOOK_REPORT_BUDGET: Duration = Duration::from_millis(500);
pub const HOOK_PROMPT_BYTES: usize = 2 * 1024;
pub const HOOK_REPLY_BYTES: usize = 1024 * 1024;
pub const MAX_PLAN_STEPS: usize = 100;
pub const PLAN_STEP_CHARS: usize = 200;
pub const QUESTION_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRoute {
    Signal,
    WorktreeCreate,
    WorktreeRemove,
    WorktreeSubagentStop,
    ModelSwitch { allow_stdout: &'static str },
}

#[derive(Debug, Clone, Copy)]
pub struct PermissionHoldHooks {
    pub event: &'static str,
    pub held_input: fn(&Value) -> Option<Value>,
    pub format_decision: fn(&PermissionDecision) -> String,
}

#[derive(Debug, Clone, Copy)]
pub struct StatuslineHooks {
    pub parse_report: fn(&Value) -> Option<AgentStatusReport>,
    pub user_command: fn(Option<&Value>) -> Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct HookSupport {
    pub empty_ack: Option<&'static str>,
    pub report_budget: Duration,
    pub exit_nonzero_to_retry: bool,
    pub route: fn(Option<&str>) -> HookRoute,
    pub trim: fn(&[u8], Option<String>) -> Option<AgentSignal>,
    pub permission_hold: Option<PermissionHoldHooks>,
    pub statusline: Option<StatuslineHooks>,
}

pub fn default_hook_route(_event: Option<&str>) -> HookRoute {
    HookRoute::Signal
}

pub fn default_held_input(payload: &Value) -> Option<Value> {
    payload.get("tool_input").cloned()
}

pub fn truncate_last_reply(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let total = text.len();
    let marker = format!("\n…(truncated, {total} bytes total)");
    let Some(budget) = max_bytes.checked_sub(marker.len()).filter(|&b| b > 0) else {
        let cut = text.floor_char_boundary(max_bytes);
        return text[..cut].to_string();
    };
    let limit = text.floor_char_boundary(budget);
    let prefix = &text[..limit];
    let min_boundary = budget / 2;
    let next_byte = text.as_bytes().get(limit).copied();
    let next_char = text[limit..].chars().next();

    let cut = if next_byte == Some(b'\n') {
        prefix.trim_end_matches('\r')
    } else if let Some(nl) = prefix
        .rfind('\n')
        .filter(|&i| i >= min_boundary && !prefix[..i].trim().is_empty())
    {
        prefix[..nl].trim_end_matches('\r')
    } else if next_char.is_some_and(char::is_whitespace) {
        prefix.trim_end()
    } else if let Some(ws) = prefix
        .rfind(char::is_whitespace)
        .filter(|&i| i >= min_boundary && !prefix[..i].trim().is_empty())
    {
        prefix[..ws].trim_end()
    } else {
        prefix
    };
    format!("{cut}{marker}")
}

pub(crate) fn truncate_bytes(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        s.truncate(s.floor_char_boundary(max_bytes));
    }
    s
}

pub(crate) fn hook_action(
    name: &str,
    input: Option<&Value>,
    harness: Option<Harness>,
) -> Option<ActionCount> {
    let naming = Naming {
        harness,
        ..Default::default()
    };
    match classify_terminal(name, input.and_then(Value::as_object), naming) {
        Call::Action(action) => Some(action),
        Call::Hidden | Call::Ask => None,
    }
}

pub(crate) fn trim_standard_hook(
    payload: &serde_json::Map<String, Value>,
    event: Option<String>,
    harness: Harness,
) -> Option<AgentSignal> {
    let text = |key: &str| payload.get(key)?.as_str().map(str::to_string);
    let event = event.or_else(|| text("hook_event_name"))?;
    let failure = || {
        text("error")
            .or_else(|| text("error_details"))
            .and_then(|e| {
                e.lines()
                    .next()
                    .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect())
            })
    };
    let tool_target = payload.get("tool_input").and_then(|input| {
        ["command", "file_path", "pattern", "url"]
            .iter()
            .find_map(|key| input.get(key)?.as_str())
            .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
    });
    let question = (payload.get("tool_input"))
        .and_then(|input| input.pointer("/questions/0/question")?.as_str())
        .map(|asked| asked.chars().take(QUESTION_CHARS).collect());
    let tool_name = text("tool_name");
    // WHY: a subagent's own calls name it, and the agent's summary counts only the agent's.
    let own_call = event == "PreToolUse" && !payload.contains_key("agent_id");
    let action = tool_name
        .as_deref()
        .filter(|_| own_call)
        .and_then(|name| hook_action(name, payload.get("tool_input"), Some(harness)));
    Some(AgentSignal {
        event,
        session_id: text("session_id"),
        source: text("source"),
        reason: text("reason").or_else(failure),
        tool_name,
        tool_target,
        question,
        action,
        notification_type: text("notification_type"),
        last_assistant_message: text("last_assistant_message")
            .map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
        turn_id: text("turn_id"),
        prompt: text("prompt").map(|p| truncate_bytes(p, HOOK_PROMPT_BYTES)),
        permission_mode: text("permission_mode"),
        effort: payload
            .get("effort")
            .and_then(|e| e.get("level")?.as_str())
            .map(str::to_string),
        model: text("model"),
        to_model: text("to_model"),
        transcript_path: text("transcript_path"),
        written_paths: standard_written_paths(payload),
        task_started: None,
        task_stopped: None,
        pending_tasks: None,
        plan: None,
    })
}

fn standard_written_paths(payload: &serde_json::Map<String, Value>) -> Vec<String> {
    let tool = payload.get("tool_name").and_then(Value::as_str);
    let (Some("Write" | "Edit" | "MultiEdit"), Some(input)) = (tool, payload.get("tool_input"))
    else {
        return Vec::new();
    };
    let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);
    let edits = input.get("edits").and_then(Value::as_array);
    let mut paths: Vec<String> = std::iter::once(input.get("file_path"))
        .chain(edits.into_iter().flatten().map(|e| e.get("file_path")))
        .filter_map(|p| p?.as_str())
        .filter_map(|p| match cwd {
            Some(cwd) => join_under(cwd, p).map(|p| p.to_string_lossy().into_owned()),
            None => Path::new(p).is_absolute().then(|| p.to_string()),
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}
