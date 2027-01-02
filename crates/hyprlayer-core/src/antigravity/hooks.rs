use std::path::Path;

use hyprlayer_models::{
    AgentSignal, AgentStatusReport, AgentTask, PtyAgentContext, TOOL_TARGET_CHARS,
};
use serde_json::Value;

use crate::contract::files::join_under;
use crate::contract::hooks::{
    HOOK_PROMPT_BYTES, HOOK_REPLY_BYTES, HOOK_REPORT_BUDGET, HookSupport, StatuslineHooks,
    default_hook_route, hook_action, truncate_bytes, truncate_last_reply,
};

pub const HOOKS: HookSupport = HookSupport {
    empty_ack: Some("{}"),
    report_budget: HOOK_REPORT_BUDGET,
    exit_nonzero_to_retry: false,
    route: default_hook_route,
    trim,
    permission_hold: None,
    statusline: Some(StatuslineHooks {
        parse_report: statusline_report,
        user_command: statusline_user_command,
    }),
};

fn non_empty_str(payload: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    payload
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn trim(raw: &[u8], event: Option<String>) -> Option<AgentSignal> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let payload = payload.as_object()?;
    let hook_event = event.or_else(|| non_empty_str(payload, "hookEventName"))?;
    let session_id = non_empty_str(payload, "conversationId");
    let model = non_empty_str(payload, "modelName");
    let cwd = non_empty_str(payload, "cwd");

    match hook_event.as_str() {
        "SessionStart" => Some(AgentSignal {
            event: "SessionStart".into(),
            session_id,
            model,
            ..Default::default()
        }),
        "PreInvocation" => trim_pre_invocation(payload, session_id, model),
        "PreToolUse" | "PostToolUse" => {
            trim_tool_use(hook_event, payload, session_id, model, cwd.as_deref())
        }
        "Stop" => trim_stop(payload, session_id, model),
        _ => None,
    }
}

fn trim_pre_invocation(
    payload: &serde_json::Map<String, Value>,
    session_id: Option<String>,
    model: Option<String>,
) -> Option<AgentSignal> {
    // WHY: PreInvocation fires before every model call in a turn; only the first starts the turn.
    if payload
        .get("invocationNum")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0)
    {
        return None;
    }
    Some(AgentSignal {
        event: "UserPromptSubmit".into(),
        session_id,
        model,
        prompt: non_empty_str(payload, "lastUserInput")
            .map(|p| truncate_bytes(p, HOOK_PROMPT_BYTES)),
        ..Default::default()
    })
}

fn trim_tool_use(
    hook_event: String,
    payload: &serde_json::Map<String, Value>,
    session_id: Option<String>,
    model: Option<String>,
    cwd: Option<&str>,
) -> Option<AgentSignal> {
    let call = payload.get("toolCall");
    let raw_name = call.and_then(|c| c.get("name")?.as_str());
    let tool_name = raw_name.map(|name| match name {
        "ask_question" => "AskUserQuestion".to_string(),
        other => other.to_string(),
    });
    let args = call.and_then(|c| c.get("args"));
    let tool_target = args.and_then(|input| {
        [
            "CommandLine",
            "command",
            "Path",
            "TargetFile",
            "file_path",
            "Query",
            "query",
            "Url",
            "url",
            "pattern",
        ]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
    });
    let written_paths = antigravity_written_paths(raw_name, args, cwd);
    let action = raw_name
        .filter(|_| hook_event == "PreToolUse")
        .and_then(|name| hook_action(name, args, None));
    Some(AgentSignal {
        event: hook_event,
        session_id,
        model,
        tool_name,
        tool_target,
        action,
        written_paths,
        ..Default::default()
    })
}

fn trim_stop(
    payload: &serde_json::Map<String, Value>,
    session_id: Option<String>,
    model: Option<String>,
) -> Option<AgentSignal> {
    let reason_kind = non_empty_str(payload, "terminationReason");
    let (mapped_event, reason, last_assistant_message, pending_tasks) = match reason_kind.as_deref()
    {
        Some("USER_CANCELED") => ("Interrupt".into(), None, None, None),
        Some("ERROR") => {
            let err = non_empty_str(payload, "error").and_then(|e| {
                e.lines()
                    .next()
                    .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect())
            });
            ("StopFailure".into(), err, None, None)
        }
        _ => {
            let (reply, tasks) = antigravity_stop_state(
                non_empty_str(payload, "transcriptPath").as_deref(),
                session_id.as_deref(),
            )
            .map(|(reply, tasks)| {
                (
                    reply.map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
                    Some(tasks),
                )
            })
            .unwrap_or((None, None));
            ("Stop".into(), None, reply, tasks)
        }
    };
    Some(AgentSignal {
        event: mapped_event,
        session_id,
        model,
        reason,
        last_assistant_message,
        pending_tasks,
        ..Default::default()
    })
}

fn antigravity_stop_state(
    transcript_path: Option<&str>,
    conversation_id: Option<&str>,
) -> Option<(Option<String>, Vec<AgentTask>)> {
    if let Some(path) = transcript_path.map(Path::new)
        && let Some(state) = super::transcript::transcript_stop_state(path)
    {
        return Some(state);
    }
    let home = std::env::home_dir()?;
    let conv_id = conversation_id?;
    super::transcript::transcript_stop_state(&super::transcript::brain_transcript_path(
        &home, conv_id,
    ))
}

fn antigravity_written_paths(
    tool_name: Option<&str>,
    args: Option<&Value>,
    cwd: Option<&str>,
) -> Vec<String> {
    let Some(
        "write_file"
        | "edit_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content",
    ) = tool_name
    else {
        return Vec::new();
    };
    let Some(args) = args else {
        return Vec::new();
    };
    let cwd = cwd.map(Path::new);
    ["Path", "TargetFile", "file_path"]
        .iter()
        .filter_map(|key| args.get(key)?.as_str())
        .filter_map(|p| match cwd {
            Some(cwd) => join_under(cwd, p).map(|p| p.to_string_lossy().into_owned()),
            None if Path::new(p).is_absolute() => Some(p.to_string()),
            None => None,
        })
        .collect()
}

fn statusline_report(payload: &Value) -> Option<AgentStatusReport> {
    payload.as_object()?;
    let text = |pointer: &str| {
        payload
            .pointer(pointer)?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let context = payload.get("context_window").and_then(|w| {
        // WHY: before the first model response `current_usage` is null and `context_window_size` may be 0.
        if w.get("current_usage").is_none_or(Value::is_null) {
            return None;
        }
        let window = u32::try_from(w.get("context_window_size")?.as_u64()?).ok()?;
        if window == 0 {
            return None;
        }
        Some(PtyAgentContext {
            tokens: u32::try_from(w.get("total_input_tokens")?.as_u64()?).ok()?,
            window,
            percent: Some(w.get("used_percentage")?.as_f64()?.round() as u32),
        })
    });
    let authenticating = payload
        .get("agent_state")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "authenticating" || s == "initializing");
    let permission_mode = if authenticating {
        None
    } else {
        Some(
            match payload.get("cycle_mode").and_then(Value::as_str) {
                Some("accept-edits") => "acceptEdits",
                Some("auto") => "auto",
                Some("plan") => "plan",
                _ => "default",
            }
            .to_string(),
        )
    };
    Some(AgentStatusReport {
        model: text("/model/id").or_else(|| text("/model/display_name")),
        effort: text("/model/effort"),
        context,
        session_id: text("/conversation_id").or_else(|| text("/session_id")),
        permission_mode,
    })
}

fn statusline_user_command(_payload: Option<&Value>) -> Option<String> {
    let home = std::env::home_dir()?;
    let file = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");
    let settings: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
    let line = settings.get("statusLine")?.as_object()?;
    if line.get("enabled").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    if line
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "command")
    {
        return None;
    }
    let command = line
        .get("command")?
        .as_str()
        .filter(|c| !c.trim().is_empty())?;
    Some(match command.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.display()),
        None => command.to_string(),
    })
}
