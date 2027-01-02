use std::path::{Path, PathBuf};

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

fn merge_user_permissions(
    user_settings: Option<&serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut permissions = user_settings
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
    permissions
}

fn permission_mode_fields(permission_mode: Option<&str>) -> Option<(&'static str, &'static str)> {
    match permission_mode {
        Some("default") => Some(("", "request-review")),
        Some("dontAsk") => Some(("", "strict")),
        Some("acceptEdits") => Some(("accept-edits", "request-review")),
        Some("auto") => Some(("auto", "request-review")),
        Some("plan") => Some(("plan", "request-review")),
        _ => None,
    }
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

    let permissions = merge_user_permissions(user_settings.as_ref());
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

    if !bypass && let Some((agent_mode, tool_permission)) = permission_mode_fields(permission_mode)
    {
        obj.insert("agentMode".into(), agent_mode.into());
        obj.insert("toolPermission".into(), tool_permission.into());
    }
    serde_json::Value::Object(obj)
}

pub struct PtyLaunchFile {
    pub rel_path: PathBuf,
    pub bytes: Vec<u8>,
}

pub struct PtyLaunchDirPlan {
    pub required_files: Vec<PtyLaunchFile>,
    pub optional_files: Vec<PtyLaunchFile>,
    pub worktree_alias_rel: &'static str,
    pub config_dir_rel: &'static str,
}

pub fn pty_launch_dir_plan(
    ctl: &Path,
    include_pre_tool_use: bool,
    identity_env: &[(String, String)],
    plugin_skill: Option<&[u8]>,
) -> PtyLaunchDirPlan {
    let required_files = vec![
        PtyLaunchFile {
            rel_path: PathBuf::from("agy/.agents/hooks.json"),
            bytes: antigravity_hooks(ctl, include_pre_tool_use)
                .to_string()
                .into_bytes(),
        },
        PtyLaunchFile {
            rel_path: PathBuf::from("agy/.agents/mcp_config.json"),
            bytes: antigravity_mcp_config(ctl, identity_env)
                .to_string()
                .into_bytes(),
        },
    ];
    let optional_files = match plugin_skill {
        Some(skill) => vec![
            PtyLaunchFile {
                rel_path: PathBuf::from("agy/.agents/plugins/hyprlayer/plugin.json"),
                bytes: br#"{"name":"hyprlayer"}"#.to_vec(),
            },
            PtyLaunchFile {
                rel_path: PathBuf::from(
                    "agy/.agents/plugins/hyprlayer/skills/orchestrate/SKILL.md",
                ),
                bytes: skill.to_vec(),
            },
        ],
        None => Vec::new(),
    };
    // WHY: agy works in the lexically first of its cwd and `--add-dir`s, whatever their order,
    // so the worktree alias (`agent-worktree`) must sort ahead of the config dir (`agy`).
    PtyLaunchDirPlan {
        required_files,
        optional_files,
        worktree_alias_rel: "agent-worktree",
        config_dir_rel: "agy",
    }
}

pub fn pty_launch_args(settings_path: &Path, add_dirs: Option<(&Path, &Path)>) -> Vec<String> {
    let mut args = vec![
        "--settings".to_string(),
        settings_path.to_string_lossy().into_owned(),
    ];
    if let Some((alias, config_dir)) = add_dirs {
        args.extend(
            [alias, config_dir]
                .into_iter()
                .flat_map(|dir| ["--add-dir".to_string(), dir.to_string_lossy().into_owned()]),
        );
    }
    args
}

// WHY: agy runs hook and statusLine commands through sh -c on Unix and cmd /c on Windows.
fn quoted_antigravity_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        format!("\"{}\"", ctl.replace('"', "\"\""))
    } else {
        sh_quote(&ctl)
    }
}
