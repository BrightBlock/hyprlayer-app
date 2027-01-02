use std::path::Path;
use std::time::Duration;

use hyprlayer_models::{AgentSignal, Harness, PermissionDecision, PlanStep, TOOL_TARGET_CHARS};
use serde_json::Value;

use crate::contract::files::join_under;
use crate::contract::hooks::{
    HOOK_PROMPT_BYTES, HOOK_REPLY_BYTES, HookSupport, MAX_PLAN_STEPS, PLAN_STEP_CHARS,
    PermissionHoldHooks, default_hook_route, hook_action, truncate_bytes, truncate_last_reply,
};

// WHY: must stay below HOOK_TIMEOUT_MS (5000) in opencode_plugin.js.
const PLUGIN_REPORT_BUDGET: Duration = Duration::from_secs(4);

pub const HOOKS: HookSupport = HookSupport {
    empty_ack: None,
    report_budget: PLUGIN_REPORT_BUDGET,
    exit_nonzero_to_retry: true,
    route: default_hook_route,
    trim,
    permission_hold: Some(PermissionHoldHooks {
        event: "PermissionRequest",
        held_input,
        format_decision: decision,
    }),
    statusline: None,
};

fn held_input(payload: &Value) -> Option<Value> {
    let ask = payload.get("data")?;
    Some(serde_json::json!({
        "action": ask.get("action"),
        "resources": ask.get("resources"),
    }))
}

fn decision(decision: &PermissionDecision) -> String {
    match decision.allow {
        true => "once".into(),
        false => "reject".into(),
    }
}

pub fn trim(raw: &[u8], _event: Option<String>) -> Option<AgentSignal> {
    let report: Value = serde_json::from_slice(raw).ok()?;
    let kind = report.get("type")?.as_str()?;
    let data = report.get("data").unwrap_or(&Value::Null);
    let flag = |key: &str| report.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let subagent = flag("subagent");
    let outside_run = !flag("busy");
    let session_id = text(data, "sessionID").filter(|_| !subagent);
    let signal = |event: &str| AgentSignal {
        event: event.into(),
        session_id: session_id.clone(),
        ..Default::default()
    };
    match kind {
        "hyprlayer.ready" => Some(AgentSignal {
            event: "SessionStart".into(),
            ..Default::default()
        }),
        _ if subagent && !kind.starts_with("permission.") && !kind.starts_with("form.") => None,
        "session.created" => Some(signal("SessionStart")),
        "session.execution.started" => Some(AgentSignal {
            prompt: text(&report, "prompt").map(|p| truncate_bytes(p, HOOK_PROMPT_BYTES)),
            ..signal("UserPromptSubmit")
        }),
        "session.execution.succeeded" => Some(AgentSignal {
            last_assistant_message: text(&report, "reply")
                .map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
            ..signal("Stop")
        }),
        "session.execution.failed" => Some(AgentSignal {
            reason: data
                .pointer("/error/message")
                .and_then(Value::as_str)
                .and_then(|e| e.lines().next())
                .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect()),
            ..signal("StopFailure")
        }),
        "session.execution.interrupted" => Some(signal("Interrupt")),
        "hyprlayer.idle" => Some(signal("Stop")),
        _ if outside_run => None,
        "session.tool.called" | "session.tool.success" | "session.tool.failed" => {
            let (name, input) = opencode_tool(&report, data)?;
            let called = kind == "session.tool.called";
            let cwd = text(&report, "cwd");
            Some(AgentSignal {
                tool_target: opencode_tool_target(&input),
                action: called
                    .then(|| hook_action(&name, Some(&input), Some(Harness::Opencode)))
                    .flatten(),
                plan: called.then(|| opencode_plan(&name, &input)).flatten(),
                written_paths: match called {
                    true => Vec::new(),
                    false => opencode_written_paths(&name, &input, cwd.as_deref()),
                },
                tool_name: Some(name),
                ..signal(if called { "PreToolUse" } else { "PostToolUse" })
            })
        }
        "permission.asked" | "permission.replied" => {
            let ask = match kind {
                "permission.asked" => data,
                _ => report.get("ask")?,
            };
            let (name, target) = opencode_permission(ask);
            Some(AgentSignal {
                tool_name: Some(name),
                tool_target: target,
                ..signal(match kind {
                    "permission.asked" => "PermissionRequest",
                    _ => "PostToolUse",
                })
            })
        }
        "form.created" | "form.replied" | "form.cancelled" => {
            if kind != "form.created" {
                report.get("ask")?;
            }
            Some(AgentSignal {
                tool_name: Some("AskUserQuestion".into()),
                ..signal(match kind {
                    "form.created" => "PreToolUse",
                    _ => "PostToolUse",
                })
            })
        }
        _ => None,
    }
}

fn opencode_tool(report: &Value, data: &Value) -> Option<(String, Value)> {
    let name = report.get("name")?.as_str().filter(|n| !n.is_empty())?;
    let input = data
        .get("input")
        .or_else(|| report.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    Some(super::normalize_tool(name, input))
}

fn opencode_tool_target(input: &Value) -> Option<String> {
    ["command", "file_path", "pattern", "url"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
}

fn opencode_plan(name: &str, input: &Value) -> Option<Vec<PlanStep>> {
    (name == "TodoWrite").then_some(())?;
    let todos = input.get("todos")?.as_array()?;
    (todos.len() <= MAX_PLAN_STEPS).then_some(())?;
    todos
        .iter()
        .map(|todo| {
            let text = |key: &str| -> Option<String> {
                Some(
                    todo.get(key)?
                        .as_str()?
                        .chars()
                        .take(PLAN_STEP_CHARS)
                        .collect(),
                )
            };
            Some(PlanStep {
                step: text("content")?,
                status: text("status")?,
            })
        })
        .collect()
}

fn opencode_written_paths(name: &str, input: &Value, cwd: Option<&str>) -> Vec<String> {
    let path = input.get("file_path").and_then(Value::as_str);
    let (Some(path), "Write" | "Edit") = (path, name) else {
        return Vec::new();
    };
    match cwd {
        Some(cwd) => join_under(Path::new(cwd), path)
            .map(|p| p.to_string_lossy().into_owned())
            .into_iter()
            .collect(),
        None if Path::new(path).is_absolute() => vec![path.to_string()],
        None => Vec::new(),
    }
}

fn opencode_permission(ask: &Value) -> (String, Option<String>) {
    let action = ask
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .unwrap_or("tool");
    let (name, _) = super::normalize_tool(action, Value::Null);
    let target = ask
        .get("resources")
        .and_then(Value::as_array)
        .and_then(|r| r.first())
        .and_then(Value::as_str)
        .map(|r| r.chars().take(TOOL_TARGET_CHARS).collect());
    (name, target)
}
