use std::path::Path;

use crate::mcp_tools::{AGENT_CTL_ENV, MCP_SERVER, all_mcp_tools};
use crate::process::sh_quote;

use super::guard::agy_mcp_rule_matches;

const HOOK_TIMEOUT_SECS: u32 = 5;

pub const ANTIGRAVITY_LEAD_MIN: [u64; 3] = [1, 6, 7];
pub const ANTIGRAVITY_PRETOOL_MIN: [u64; 3] = [1, 6, 7];

pub fn include_pre_tool_use(version: Option<[u64; 3]>) -> bool {
    version.is_some_and(|v| v >= ANTIGRAVITY_PRETOOL_MIN)
}

pub async fn include_pre_tool_use_for_command(
    command: &str,
    detected_path: Option<&str>,
    detected_version: Option<&str>,
) -> bool {
    let custom = !command.is_empty() && command != "agy" && detected_path != Some(command);
    let version = if custom {
        crate::process::binaries::probe_version(Path::new(command))
            .await
            .as_deref()
            .and_then(crate::process::binaries::parse_semver)
    } else {
        detected_version.and_then(crate::process::binaries::parse_semver)
    };
    include_pre_tool_use(version)
}

fn mcp_env(identity_env: &[(String, String)]) -> impl Iterator<Item = &(String, String)> {
    identity_env.iter().filter(|(k, _)| k != AGENT_CTL_ENV)
}

pub fn antigravity_mcp_allow_rules() -> Vec<String> {
    all_mcp_tools()
        .map(|tool| format!("mcp({MCP_SERVER}/{tool})"))
        .collect()
}

pub fn antigravity_acp_mcp_server(
    ctl: &Path,
    identity_env: &[(String, String)],
) -> serde_json::Value {
    let env: Vec<serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| serde_json::json!({ "name": k, "value": v }))
        .collect();
    serde_json::json!({
        "name": MCP_SERVER,
        "command": ctl.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
    })
}

pub fn antigravity_mcp_config(ctl: &Path, identity_env: &[(String, String)]) -> serde_json::Value {
    let env: serde_json::Map<String, serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    serde_json::json!({ "mcpServers": { MCP_SERVER: {
        "command": ctl.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
    } } })
}

pub fn antigravity_hooks(ctl: &Path, include_pre_tool_use: bool) -> serde_json::Value {
    let ctl = quoted_antigravity_ctl(ctl);
    let handler = |event: &str| {
        serde_json::json!({
            "type": "command",
            "command": format!("{ctl} hook antigravity {event}"),
            "timeout": HOOK_TIMEOUT_SECS,
        })
    };
    let mut hooks = serde_json::Map::new();
    hooks.insert(
        "SessionStart".into(),
        serde_json::json!([handler("SessionStart")]),
    );
    hooks.insert(
        "PreInvocation".into(),
        serde_json::json!([handler("PreInvocation")]),
    );
    if include_pre_tool_use {
        hooks.insert(
            "PreToolUse".into(),
            serde_json::json!([{ "matcher": "*", "hooks": [handler("PreToolUse")] }]),
        );
    }
    hooks.insert(
        "PostToolUse".into(),
        serde_json::json!([{ "matcher": "*", "hooks": [handler("PostToolUse")] }]),
    );
    hooks.insert("Stop".into(), serde_json::json!([handler("Stop")]));
    serde_json::json!({ "hyprlayer": hooks })
}

pub fn antigravity_settings(
    ctl: &Path,
    home: &Path,
    permission_mode: Option<&str>,
    bypass: bool,
) -> serde_json::Value {
    let user_settings: Option<serde_json::Value> = std::fs::read(
        home.join(".gemini")
            .join("antigravity-cli")
            .join("settings.json"),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice(&bytes).ok());

    let user_sl = user_settings
        .as_ref()
        .and_then(|s| s.get("statusLine")?.as_object())
        .filter(|sl| {
            sl.get("enabled").and_then(serde_json::Value::as_bool) != Some(false)
                && sl
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|c| !c.trim().is_empty())
        });
    let (stack_with_default, padding) = match user_sl {
        Some(sl) => (
            sl.get("stack_with_default")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            sl.get("padding")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        ),
        None => (true, 0),
    };

    let mut permissions = user_settings
        .as_ref()
        .and_then(|s| s.get("permissions")?.as_object())
        .cloned()
        .unwrap_or_default();
    let user_rules = |key: &str| -> Vec<String> {
        permissions
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let user_deny = user_rules("deny");
    let user_ask = user_rules("ask");
    let mut allow = user_rules("allow");
    for tool in all_mcp_tools() {
        let blocked = user_deny
            .iter()
            .chain(&user_ask)
            .any(|rule| agy_mcp_rule_matches(rule, MCP_SERVER, tool));
        if blocked {
            continue;
        }
        let rule = format!("mcp({MCP_SERVER}/{tool})");
        if !allow.iter().any(|existing| existing == &rule) {
            allow.push(rule);
        }
    }
    permissions.insert("allow".into(), serde_json::json!(allow));

    let ctl = quoted_antigravity_ctl(ctl);
    let mut obj = serde_json::Map::new();
    obj.insert(
        "statusLine".into(),
        serde_json::json!({
            "type": "command",
            "command": format!("{ctl} statusline antigravity"),
            "stack_with_default": stack_with_default,
            "padding": padding,
        }),
    );
    obj.insert("permissions".into(), serde_json::Value::Object(permissions));
    obj.insert("showFeedbackSurvey".into(), false.into());

    if !bypass {
        match permission_mode {
            Some("default") => {
                obj.insert("agentMode".into(), "".into());
                obj.insert("toolPermission".into(), "request-review".into());
            }
            Some("dontAsk") => {
                obj.insert("agentMode".into(), "".into());
                obj.insert("toolPermission".into(), "strict".into());
            }
            Some("acceptEdits") => {
                obj.insert("agentMode".into(), "accept-edits".into());
                obj.insert("toolPermission".into(), "request-review".into());
            }
            Some("auto") => {
                obj.insert("agentMode".into(), "auto".into());
                obj.insert("toolPermission".into(), "request-review".into());
            }
            Some("plan") => {
                obj.insert("agentMode".into(), "plan".into());
                obj.insert("toolPermission".into(), "request-review".into());
            }
            _ => {}
        }
    }
    serde_json::Value::Object(obj)
}

fn quoted_antigravity_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        format!("\"{}\"", ctl.replace('"', "\"\""))
    } else {
        sh_quote(&ctl)
    }
}
