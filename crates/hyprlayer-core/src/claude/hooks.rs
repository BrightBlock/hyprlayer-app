use std::path::PathBuf;

use hyprlayer_models::{
    AgentSignal, AgentStatusReport, AgentTask, Harness, PermissionDecision, PtyAgentContext,
};
use serde_json::Value;

use crate::contract::hooks::{
    HOOK_REPORT_BUDGET, HookRoute, HookSupport, PermissionHoldHooks, StatuslineHooks,
    default_held_input, trim_standard_hook,
};

const ALLOW_SWITCH: &str =
    r#"{"hookSpecificOutput":{"hookEventName":"PreModelSwitch","permissionDecision":"allow"}}"#;

pub const HOOKS: HookSupport = HookSupport {
    empty_ack: None,
    report_budget: HOOK_REPORT_BUDGET,
    exit_nonzero_to_retry: false,
    route,
    trim,
    permission_hold: Some(PermissionHoldHooks {
        event: "PermissionRequest",
        held_input: default_held_input,
        format_decision: decision,
    }),
    statusline: Some(StatuslineHooks {
        parse_report: statusline_report,
        user_command: statusline_user_command,
    }),
};

fn route(event: Option<&str>) -> HookRoute {
    match event {
        Some("WorktreeCreate") => HookRoute::WorktreeCreate,
        Some("WorktreeRemove") => HookRoute::WorktreeRemove,
        Some("SubagentStop") => HookRoute::WorktreeSubagentStop,
        Some("PreModelSwitch") => HookRoute::ModelSwitch {
            allow_stdout: ALLOW_SWITCH,
        },
        _ => HookRoute::Signal,
    }
}

pub fn trim(raw: &[u8], event: Option<String>) -> Option<AgentSignal> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let payload = payload.as_object()?;
    let signal = trim_standard_hook(payload, event, Harness::Claude)?;
    let (task_started, task_stopped) = if signal.event == "PostToolUse" {
        claude_post_tool_tasks(signal.tool_name.as_deref(), payload)
    } else {
        (None, None)
    };
    let source = signal.source.or_else(|| {
        (signal.event == "PermissionRequest" && payload.contains_key("agent_id"))
            .then(|| "subagent".to_string())
    });
    Some(AgentSignal {
        source,
        task_started,
        task_stopped,
        ..signal
    })
}

fn decision(decision: &PermissionDecision) -> String {
    let behavior = if decision.allow { "allow" } else { "deny" };
    let verdict = match &decision.message {
        Some(message) => serde_json::json!({ "behavior": behavior, "message": message }),
        None => serde_json::json!({ "behavior": behavior }),
    };
    serde_json::json!({ "hookSpecificOutput": {
        "hookEventName": "PermissionRequest",
        "decision": verdict,
    } })
    .to_string()
}

fn claude_post_tool_tasks(
    tool_name: Option<&str>,
    payload: &serde_json::Map<String, Value>,
) -> (Option<AgentTask>, Option<String>) {
    let input = payload.get("tool_input");
    let response = payload.get("tool_response");
    match tool_name {
        Some("Bash") => {
            let id = response
                .and_then(|r| r.get("backgroundTaskId")?.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    response
                        .and_then(Value::as_str)
                        .and_then(extract_claude_bg_id)
                });
            (
                id.map(|id| AgentTask {
                    id,
                    label: super::task_log::task_label("Bash", input),
                }),
                None,
            )
        }
        Some("Monitor") => {
            let id = response
                .and_then(|r| r.get("taskId")?.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (
                id.map(|id| AgentTask {
                    id,
                    label: super::task_log::task_label("Monitor", input),
                }),
                None,
            )
        }
        Some("TaskStop") => {
            let id = response
                .and_then(|r| r.get("task_id")?.as_str())
                .or_else(|| input.and_then(|i| i.get("task_id")?.as_str()))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (None, id)
        }
        _ => (None, None),
    }
}

fn extract_claude_bg_id(text: &str) -> Option<String> {
    for prefix in [
        "Command running in background with ID: ",
        "moved to the background (ID: ",
    ] {
        if let Some((_, rest)) = text.split_once(prefix) {
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

fn statusline_report(payload: &Value) -> Option<AgentStatusReport> {
    payload.as_object()?;
    let text = |pointer: &str| payload.pointer(pointer)?.as_str().map(str::to_string);
    let context = payload.get("context_window").and_then(|w| {
        Some(PtyAgentContext {
            tokens: u32::try_from(w.get("total_input_tokens")?.as_u64()?).ok()?,
            window: u32::try_from(w.get("context_window_size")?.as_u64()?).ok()?,
            percent: Some(w.get("used_percentage")?.as_f64()?.round() as u32),
        })
    });
    Some(AgentStatusReport {
        model: text("/model/id"),
        effort: text("/effort/level"),
        context,
        session_id: None,
        permission_mode: None,
    })
}

fn statusline_user_command(payload: Option<&Value>) -> Option<String> {
    let project = payload
        .and_then(|p| {
            p.pointer("/workspace/project_dir")
                .or_else(|| p.pointer("/workspace/current_dir"))
                .or_else(|| p.get("cwd"))
        })
        .and_then(Value::as_str)
        .map(|dir| PathBuf::from(dir).join(".claude"));
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".claude")));
    let files = project
        .iter()
        .flat_map(|dir| [dir.join("settings.local.json"), dir.join("settings.json")])
        .chain(user.map(|dir| dir.join("settings.json")));
    for file in files {
        let Some(settings) = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let Some(line) = settings.get("statusLine") else {
            continue;
        };
        if line.get("type")?.as_str()? != "command" {
            return None;
        }
        return line.get("command")?.as_str().map(str::to_string);
    }
    None
}
