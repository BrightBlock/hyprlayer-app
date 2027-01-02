use hyprlayer_models::PermissionMode;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub enum ParsedLine {
    Init {
        claude_session_id: Option<String>,
        model: Option<String>,
        tools: Vec<String>,
        mcp_servers: Vec<String>,
    },
    System {
        subtype: String,
    },
    /// Claude settled an ask itself: answered over Remote Control, by a hook, or cut off by an interrupt.
    ControlCancel {
        request_id: String,
    },
    Assistant {
        blocks: Vec<Block>,
        context_tokens: Option<u32>,
        parent_id: Option<String>,
        /// claude's API failure class, e.g. `authentication_failed`.
        error: Option<String>,
    },
    User {
        blocks: Vec<Block>,
        parent_id: Option<String>,
        uuid: Option<String>,
        is_replay: bool,
        is_synthetic: bool,
        origin: Option<Origin>,
    },
    PartialText {
        text: String,
        parent_id: Option<String>,
    },
    /// An MCP server asking the user for input; we have no form for it.
    Elicitation {
        request_id: String,
    },
    PromptHook {
        request_id: String,
        prompt: String,
    },
    CanUseTool {
        request_id: String,
        tool_name: String,
        input: Value,
        tool_use_id: Option<String>,
        agent_id: Option<String>,
        rule_forced: bool,
    },
    Result {
        is_error: bool,
        subtype: Option<String>,
        terminal_reason: Option<String>,
        total_cost_usd: Option<f64>,
        num_turns: Option<u32>,
        stop_reason: Option<String>,
        context_tokens: Option<u32>,
        context_windows: Vec<(String, u32)>,
    },
    /// A compaction began, or settled: succeeded, failed or cancelled.
    Compacting {
        active: bool,
    },
    CompactBoundary {
        trigger: String,
        pre_tokens: Option<u32>,
        post_tokens: Option<u32>,
    },
    TaskNotification {
        task_id: String,
        tool_use_id: Option<String>,
        status: String,
    },
    TaskStarted {
        task_id: String,
        tool_use_id: String,
    },
    TaskMoved {
        task_id: String,
    },
    CommandLifecycle {
        command_uuid: String,
        state: String,
        wakeup: bool,
    },
    MessageHeld {
        to: String,
    },
    PermissionMode {
        mode: PermissionMode,
    },
    ControlResponse {
        request_id: String,
        ok: bool,
        payload: Value,
    },
    Unknown {
        raw: String,
    },
}

#[derive(Debug, Clone)]
pub enum Origin {
    Human,
    Peer {
        name: Option<String>,
        address: Option<String>,
        pid: Option<u32>,
        body: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum Block {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    Other {
        kind: String,
    },
}

pub fn parse_line(line: &str) -> ParsedLine {
    let trimmed = line.trim();
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        return ParsedLine::Unknown {
            raw: trimmed.to_string(),
        };
    };
    match v.get("type").and_then(Value::as_str) {
        Some("system") => {
            let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("");
            match subtype {
                "init" => ParsedLine::Init {
                    claude_session_id: str_field(&v, "session_id"),
                    model: str_field(&v, "model"),
                    tools: string_list(v.get("tools")),
                    mcp_servers: mcp_server_names(v.get("mcp_servers")),
                },
                "informational" => match held_recipient(&v) {
                    Some(to) => ParsedLine::MessageHeld { to },
                    None => ParsedLine::System {
                        subtype: "informational".into(),
                    },
                },
                "compact_boundary" => {
                    let meta = v.get("compact_metadata");
                    let trigger = meta
                        .and_then(|m| m.get("trigger"))
                        .and_then(Value::as_str)
                        .unwrap_or("auto")
                        .to_string();
                    let tokens = |key: &str| {
                        meta.and_then(|m| m.get(key))
                            .and_then(Value::as_u64)
                            .map(|n| n.min(u32::MAX as u64) as u32)
                    };
                    ParsedLine::CompactBoundary {
                        trigger,
                        pre_tokens: tokens("pre_tokens"),
                        post_tokens: tokens("post_tokens"),
                    }
                }
                "task_notification" => match str_field(&v, "task_id") {
                    Some(task_id) => ParsedLine::TaskNotification {
                        task_id,
                        tool_use_id: str_field(&v, "tool_use_id"),
                        status: str_field(&v, "status").unwrap_or_default(),
                    },
                    None => ParsedLine::System {
                        subtype: "task_notification".into(),
                    },
                },
                "task_started" => match str_field(&v, "tool_use_id") {
                    Some(tool_use_id) => ParsedLine::TaskStarted {
                        task_id: str_field(&v, "task_id").unwrap_or_default(),
                        tool_use_id,
                    },
                    None => ParsedLine::System {
                        subtype: "task_started".into(),
                    },
                },
                "task_updated"
                    if v.pointer("/patch/is_backgrounded") == Some(&Value::Bool(true)) =>
                {
                    ParsedLine::TaskMoved {
                        task_id: str_field(&v, "task_id").unwrap_or_default(),
                    }
                }
                "status" if v.get("status").and_then(Value::as_str) == Some("compacting") => {
                    ParsedLine::Compacting { active: true }
                }
                "status" if v.get("compact_result").is_some() => {
                    ParsedLine::Compacting { active: false }
                }
                // Sent on every mode change, including an approved ExitPlanMode.
                "status" => match v
                    .get("permissionMode")
                    .and_then(|m| serde_json::from_value(m.clone()).ok())
                {
                    Some(mode) => ParsedLine::PermissionMode { mode },
                    None => ParsedLine::System {
                        subtype: "status".into(),
                    },
                },
                other => ParsedLine::System {
                    subtype: other.to_string(),
                },
            }
        }
        Some("queue-operation") => parse_queue_operation(&v),
        Some("assistant") => ParsedLine::Assistant {
            blocks: parse_blocks(v.get("message")),
            context_tokens: context_tokens(v.get("message").and_then(|m| m.get("usage"))),
            parent_id: str_field(&v, "parent_tool_use_id"),
            error: str_field(&v, "error"),
        },
        Some("user") => {
            let is_synthetic = v
                .get("isSynthetic")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_replay = v.get("isReplay").and_then(Value::as_bool).unwrap_or(false);
            // claude sends a manual /compact's summary as plain string content.
            let blocks = match v.pointer("/message/content").and_then(Value::as_str) {
                Some(text) if is_synthetic || is_replay => vec![Block::Text {
                    text: text.to_string(),
                }],
                _ => parse_blocks(v.get("message")),
            };
            ParsedLine::User {
                blocks,
                parent_id: str_field(&v, "parent_tool_use_id"),
                uuid: str_field(&v, "uuid"),
                is_replay,
                is_synthetic,
                origin: v.get("origin").and_then(parse_origin),
            }
        }
        Some("stream_event") => parse_stream_event(&v),
        Some("result") => ParsedLine::Result {
            is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            subtype: str_field(&v, "subtype"),
            terminal_reason: str_field(&v, "terminal_reason"),
            total_cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
            num_turns: v.get("num_turns").and_then(Value::as_u64).map(|n| n as u32),
            stop_reason: str_field(&v, "stop_reason"),
            context_tokens: context_tokens(v.get("usage")),
            context_windows: context_windows(v.get("modelUsage")),
        },
        Some("control_request") => parse_control_request(&v),
        Some("control_response") => parse_control_response(&v),
        Some("control_cancel_request") => match str_field(&v, "request_id") {
            Some(request_id) => ParsedLine::ControlCancel { request_id },
            None => ParsedLine::System {
                subtype: "control_cancel_request".into(),
            },
        },
        Some("rate_limit_event") => ParsedLine::System {
            subtype: "rate_limit".into(),
        },
        Some("tool_progress") => ParsedLine::System {
            subtype: "tool_progress".into(),
        },
        // `/clear`; the init that follows carries the new conversation's id.
        Some("conversation_reset") => ParsedLine::System {
            subtype: "conversation_reset".into(),
        },
        Some("command_lifecycle") => match str_field(&v, "command_uuid") {
            Some(command_uuid) => ParsedLine::CommandLifecycle {
                command_uuid,
                state: str_field(&v, "state").unwrap_or_default(),
                wakeup: v.get("wakeup_source").is_some_and(Value::is_string),
            },
            None => ParsedLine::System {
                subtype: "command_lifecycle".into(),
            },
        },
        _ => ParsedLine::Unknown {
            raw: trimmed.to_string(),
        },
    }
}

fn parse_origin(origin: &Value) -> Option<Origin> {
    match origin.get("kind")?.as_str()? {
        "human" => Some(Origin::Human),
        // WHY: a subagent's final report, which its finished task already shows.
        "peer" if origin["handback"] == true => None,
        "peer" => Some(Origin::Peer {
            name: str_field(origin, "name").filter(|name| !name.trim().is_empty()),
            address: str_field(origin, "from"),
            pid: origin
                .get("verifiedPeerPid")
                .and_then(Value::as_u64)
                .and_then(|pid| pid.try_into().ok()),
            body: str_field(origin, "body"),
        }),
        _ => None,
    }
}

fn held_recipient(v: &Value) -> Option<String> {
    let (to, _) = v
        .get("content")?
        .as_str()?
        .strip_prefix("Cross-session message held by the receiving session (recipient: ")?
        .split_once("). ")?;
    Some(to.trim_start_matches('@').to_string())
}

fn parse_stream_event(v: &Value) -> ParsedLine {
    let event = v.get("event");
    let text = event
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("content_block_delta"))
        .and_then(|e| e.get("delta"))
        .filter(|d| d.get("type").and_then(Value::as_str) == Some("text_delta"))
        .and_then(|d| d.get("text"))
        .and_then(Value::as_str);
    match text {
        Some(text) => ParsedLine::PartialText {
            text: text.to_string(),
            parent_id: str_field(v, "parent_tool_use_id"),
        },
        None => ParsedLine::System {
            subtype: "stream_event".into(),
        },
    }
}

fn request_field<'a>(request: &'a Value, key: &str) -> Option<&'a str> {
    request.get(key).and_then(Value::as_str)
}

fn parse_queue_operation(v: &Value) -> ParsedLine {
    let content = v.get("content").and_then(Value::as_str).unwrap_or("");
    if content.contains("<task-notification>")
        && let Some(task_id) = xml_tag(content, "task-id")
    {
        return ParsedLine::TaskNotification {
            task_id: task_id.to_string(),
            tool_use_id: xml_tag(content, "tool-use-id").map(str::to_string),
            status: xml_tag(content, "status")
                .map(str::to_string)
                .unwrap_or_default(),
        };
    }
    ParsedLine::System {
        subtype: "queue-operation".into(),
    }
}

fn xml_tag<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&close)? + start;
    Some(s[start..end].trim())
}

fn parse_control_response(v: &Value) -> ParsedLine {
    let resp = v.get("response");
    match resp
        .and_then(|r| r.get("request_id"))
        .and_then(Value::as_str)
    {
        Some(id) => ParsedLine::ControlResponse {
            request_id: id.to_string(),
            ok: resp.and_then(|r| r.get("subtype")).and_then(Value::as_str) == Some("success"),
            payload: resp
                .and_then(|r| r.get("response"))
                .cloned()
                .or_else(|| {
                    resp?
                        .get("error")
                        .map(|e| serde_json::json!({ "error": e }))
                })
                .unwrap_or(Value::Null),
        },
        None => ParsedLine::System {
            subtype: "control_response".into(),
        },
    }
}

fn parse_control_request(v: &Value) -> ParsedLine {
    parse_can_use_tool(v)
        .or_else(|| parse_elicitation(v))
        .or_else(|| parse_prompt_hook(v))
        .unwrap_or_else(|| ParsedLine::Unknown { raw: v.to_string() })
}

fn parse_elicitation(v: &Value) -> Option<ParsedLine> {
    (request_field(v.get("request")?, "subtype") == Some("elicitation")).then_some(())?;
    Some(ParsedLine::Elicitation {
        request_id: str_field(v, "request_id")?,
    })
}

fn parse_prompt_hook(v: &Value) -> Option<ParsedLine> {
    let request = v.get("request")?;
    (request_field(request, "subtype") == Some("hook_callback")).then_some(())?;
    let prompt = request.pointer("/input/prompt").and_then(Value::as_str);
    Some(ParsedLine::PromptHook {
        request_id: str_field(v, "request_id")?,
        prompt: prompt.unwrap_or_default().to_string(),
    })
}

fn parse_can_use_tool(v: &Value) -> Option<ParsedLine> {
    let request = v.get("request")?;
    (request_field(request, "subtype") == Some("can_use_tool")).then_some(())?;
    Some(ParsedLine::CanUseTool {
        request_id: str_field(v, "request_id")?,
        tool_name: request_field(request, "tool_name")?.to_string(),
        input: request.get("input").cloned().unwrap_or(Value::Null),
        tool_use_id: str_field(request, "tool_use_id"),
        agent_id: str_field(request, "agent_id"),
        rule_forced: claude_rule_forced(request),
    })
}

fn claude_rule_forced(request: &Value) -> bool {
    let non_empty = |key: &str| request_field(request, key).filter(|s| !s.is_empty());
    let reason_type = non_empty("decision_reason_type");
    let rule_reason = reason_type == Some("rule")
        && non_empty("decision_reason_rule_source") != Some("mcpServerPolicy");
    let hook_reason = reason_type == Some("hook")
        || request.get("hook_forced_ask").and_then(Value::as_bool) == Some(true);
    rule_reason
        || hook_reason
        || non_empty("matched_ask_rule").is_some()
        || non_empty("ask_rule_source").is_some()
}

fn parse_blocks(message: Option<&Value>) -> Vec<Block> {
    let Some(content) = message
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    content
        .iter()
        .map(|b| match b.get("type").and_then(Value::as_str) {
            Some("text") => Block::Text {
                text: b
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
            Some("thinking") => Block::Thinking {
                text: b
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
            Some("tool_use") => Block::ToolUse {
                id: str_field(b, "id").unwrap_or_default(),
                name: str_field(b, "name").unwrap_or_default(),
                input: b.get("input").cloned().unwrap_or(Value::Null),
            },
            Some("tool_result") => Block::ToolResult {
                tool_use_id: str_field(b, "tool_use_id").unwrap_or_default(),
                content: tool_result_text(b.get("content")),
                is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            },
            Some(other) => Block::Other {
                kind: other.to_string(),
            },
            None => Block::Other {
                kind: "unknown".into(),
            },
        })
        .collect()
}

fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn context_tokens(usage: Option<&Value>) -> Option<u32> {
    let usage = usage?;
    let source = usage
        .get("iterations")
        .and_then(Value::as_array)
        .and_then(|iters| iters.last())
        .unwrap_or(usage);
    let field = |key: &str| source.get(key).and_then(Value::as_u64).unwrap_or(0);
    let total = field("input_tokens")
        + field("cache_read_input_tokens")
        + field("cache_creation_input_tokens");
    (total > 0).then_some(total.min(u32::MAX as u64) as u32)
}

fn context_windows(model_usage: Option<&Value>) -> Vec<(String, u32)> {
    model_usage
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(model, usage)| {
            let window = usage.get("contextWindow").and_then(Value::as_u64)?;
            (window > 0).then(|| (model.clone(), window.min(u32::MAX as u64) as u32))
        })
        .collect()
}

fn mcp_server_names(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|s| str_field(s, "name")).collect())
        .unwrap_or_default()
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `uuid` makes claude report the message's fate in `command_lifecycle` frames.
pub fn user_turn_json(session_id: &str, text: &str, uuid: &str) -> String {
    json!({
        "type": "user",
        "message": { "role": "user", "content": text },
        "parent_tool_use_id": null,
        "session_id": session_id,
        "uuid": uuid,
    })
    .to_string()
}

pub fn elicitation_decline_json(request_id: &str) -> String {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": { "action": "decline" },
        },
    })
    .to_string()
}

pub fn prompt_hook_json(request_id: &str) -> String {
    control_request_json(
        request_id,
        "initialize",
        json!({ "hooks": { "UserPromptSubmit": [{ "hookCallbackIds": ["stopped"] }] } }),
    )
}

pub fn prompt_hook_answer_json(request_id: &str, context: Option<&str>) -> String {
    let answer = context.map_or_else(
        || json!({}),
        |context| {
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "additionalContext": context,
                },
            })
        },
    );
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": answer,
        },
    })
    .to_string()
}

pub fn permission_response_json(
    request_id: &str,
    allow: bool,
    updated_input: Option<Value>,
    message: Option<&str>,
) -> String {
    let inner = if allow {
        json!({
            "behavior": "allow",
            "updatedInput": updated_input.unwrap_or_else(|| json!({})),
        })
    } else {
        json!({
            "behavior": "deny",
            "message": message.unwrap_or("Denied by the user."),
        })
    };
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": inner,
        },
    })
    .to_string()
}

pub fn control_request_json(request_id: &str, subtype: &str, extra: Value) -> String {
    let mut request = json!({ "subtype": subtype });
    if let Value::Object(map) = extra {
        for (k, v) in map {
            request[k] = v;
        }
    }
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": request,
    })
    .to_string()
}
