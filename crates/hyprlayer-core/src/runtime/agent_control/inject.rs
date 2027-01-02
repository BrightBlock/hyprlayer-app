//! What a launch injects so an engine reports back and reaches the `hyprlayer` MCP server.

use std::path::Path;

use crate::runtime::terminals::sh_quote;

pub const CLAUDE_HOOK_EVENTS: [&str; 14] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    // Fires instead of `Stop` when an API or auth error ends the turn.
    "StopFailure",
    "SessionEnd",
    "PostModelSwitch",
    // Asks the server rather than reports: it answers claude's "Switch model?" dialog for the bar.
    "PreModelSwitch",
    // Answers with a path: the server's workstream, else claude's own layout, made by the face.
    "WorktreeCreate",
    // Archive the workstream claude is done with: on a remove, or a subagent that changed nothing.
    "WorktreeRemove",
    "SubagentStop",
];

pub const CODEX_HOOK_EVENTS: [&str; 8] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

/// The oldest codex every injected flag was probed on.
pub const CODEX_HOOKS_MIN: [u64; 3] = [0, 164, 0];
pub const CODEX_LEAD_MIN: [u64; 3] = [0, 174, 0];
pub const ANTIGRAVITY_LEAD_MIN: [u64; 3] = [1, 6, 7];
pub const ANTIGRAVITY_PRETOOL_MIN: [u64; 3] = [1, 6, 7];

const HOOK_TIMEOUT_SECS: u32 = 5;
/// Above the face's 90 s budget for the server's create plus its local fallback.
const WORKTREE_CREATE_TIMEOUT_SECS: u32 = 120;
const PERMISSION_HOLD_TIMEOUT_SECS: u32 = 600;

const MCP_SERVER: &str = "hyprlayer";
/// Above the 600 s cap on a wait, so codex never cuts one short.
const MCP_TOOL_TIMEOUT_SECS: u32 = 610;

/// Tools that only read, or only reach the user; safe to allow without a prompt.
pub const READ_TOOLS: [&str; 14] = [
    "whoami",
    "list_workstreams",
    "list_agents",
    "read_agent",
    "list_docs",
    "read_doc",
    "pr_status",
    "git_status",
    "script_output",
    "notify_user",
    "request_attention",
    "read_terminal",
    "wake_when",
    "read_prompt",
];

pub const ACTION_TOOLS: [&str; 38] = [
    "answer_prompt",
    "spawn_agent",
    "wait_agent",
    "message_agent",
    "prompt_and_wait",
    "stop_agent",
    "kill_agent",
    "archive_agent",
    "archive_workstream",
    "answer_question",
    "set_agent_title",
    "lead_memory",
    "list_leads",
    "read_lead_thread",
    "message_lead",
    "hand_over",
    "update_handover",
    "commit_workstream",
    "queue_add",
    "queue_list",
    "queue_start",
    "queue_done",
    "queue_remove",
    "merge_line",
    "merge_line_join",
    "merge_line_move",
    "merge_line_take_out",
    "merge_line_resume",
    "create_workstream",
    "approve_plan",
    "validate_plan",
    "start_goal",
    "stop_goal",
    "run_script",
    "stop_script",
    "comment",
    "resolve_comment",
    "reveal",
];

pub fn all_mcp_tools() -> impl Iterator<Item = &'static str> {
    READ_TOOLS.into_iter().chain(ACTION_TOOLS)
}

pub fn is_mcp_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name) || ACTION_TOOLS.contains(&name)
}

pub fn is_hyprlayer_mcp_tool(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__hyprlayer__")
        .is_some_and(is_mcp_tool)
}
pub fn mcp_allow_rules() -> Vec<String> {
    all_mcp_tools()
        .map(|tool| format!("mcp__{MCP_SERVER}__{tool}"))
        .collect()
}

/// The identity env the MCP process needs; the ctl path is its command, not its env.
fn mcp_env(identity_env: &[(String, String)]) -> impl Iterator<Item = &(String, String)> {
    identity_env
        .iter()
        .filter(|(k, _)| k != super::AGENT_ENV[0])
}

/// claude's `--mcp-config` JSON for the `hyprlayer` server.
pub fn claude_mcp_config(ctl: &Path, identity_env: &[(String, String)]) -> serde_json::Value {
    let env: serde_json::Map<String, serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    serde_json::json!({ "mcpServers": { MCP_SERVER: {
        "type": "stdio",
        "command": ctl.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
    } } })
}

/// codex's `-c mcp_servers.hyprlayer.*` pairs; `None` when a value can't be a TOML literal.
pub fn codex_mcp_args(
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
) -> Option<Vec<String>> {
    let args = if read_only {
        "['mcp','--read-only']"
    } else {
        "['mcp']"
    };
    let env = mcp_env(identity_env)
        .map(|(k, v)| Some(format!("{k}={}", toml_literal(v)?)))
        .collect::<Option<Vec<_>>>()?
        .join(",");
    let key = format!("mcp_servers.{MCP_SERVER}");
    let pairs = [
        format!("{key}.command={}", toml_literal(ctl.to_str()?)?),
        format!("{key}.args={args}"),
        format!("{key}.env={{{env}}}"),
        format!("{key}.default_tools_approval_mode='approve'"),
        format!("{key}.tool_timeout_sec={MCP_TOOL_TIMEOUT_SECS}"),
    ];
    Some(
        pairs
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect(),
    )
}

pub fn claude_settings(ctl: &Path, with_mcp_allow: bool) -> serde_json::Value {
    let ctl = quoted_ctl(ctl);
    let hooks: serde_json::Map<String, serde_json::Value> = CLAUDE_HOOK_EVENTS
        .iter()
        .map(|event| {
            let hook = serde_json::json!([{ "hooks": [{
                "type": "command",
                "command": format!("{ctl} hook claude {event}"),
                "timeout": match *event {
                    "WorktreeCreate" => WORKTREE_CREATE_TIMEOUT_SECS,
                    "PermissionRequest" => PERMISSION_HOLD_TIMEOUT_SECS,
                    _ => HOOK_TIMEOUT_SECS,
                },
            }] }]);
            (event.to_string(), hook)
        })
        .collect();
    // Replaces the user's own statusLine for this launch; the face runs theirs in turn.
    let status_line =
        serde_json::json!({ "type": "command", "command": format!("{ctl} statusline claude") });
    let mut obj = serde_json::Map::new();
    obj.insert("hooks".into(), serde_json::Value::Object(hooks));
    obj.insert("statusLine".into(), status_line);
    if with_mcp_allow {
        obj.insert(
            "permissions".into(),
            serde_json::json!({ "allow": mcp_allow_rules() }),
        );
    }
    serde_json::Value::Object(obj)
}

pub fn lead_guard_hooks(ctl: &Path, checkout: &str) -> serde_json::Value {
    let command = format!("{} lead-guard {}", quoted_ctl(ctl), sh_quote(checkout));
    serde_json::json!({ "PreToolUse": [{
        "matcher": "Bash|Edit|Write|NotebookEdit",
        "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS, "onFailure": "block" }],
    }] })
}

fn codex_shell_quote(s: &str) -> String {
    #[cfg(windows)]
    {
        format!("'{}'", s.replace('\'', "''"))
    }
    #[cfg(not(windows))]
    {
        sh_quote(s)
    }
}

fn codex_invoke(ctl: &str) -> String {
    #[cfg(windows)]
    {
        format!("& {}", codex_shell_quote(ctl))
    }
    #[cfg(not(windows))]
    {
        codex_shell_quote(ctl)
    }
}

pub fn codex_lead_guard_command(ctl: &Path, checkout: &str) -> String {
    format!(
        "{} lead-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(checkout)
    )
}

pub fn codex_helper_guard_command(ctl: &Path, policy_path: &Path) -> String {
    format!(
        "{} helper-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(&policy_path.to_string_lossy())
    )
}

/// claude runs hooks and the statusLine through Git Bash on Windows, and `sh` elsewhere.
pub(crate) fn quoted_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        sh_quote(&msys_program(&ctl))
    } else {
        sh_quote(&ctl)
    }
}

/// Double-quoted, bash turns `\\server` into `\server`; MSYS runs `C:/…` and `//server/share/…`.
pub(crate) fn msys_program(path: &str) -> String {
    path.replace('\\', "/")
}

/// Runs `-c` hooks without codex's trust review; the TUI's flag, wherever the hooks are set.
pub const CODEX_HOOK_TRUST: &str = "--dangerously-bypass-hook-trust";

pub const CLAUDE_HOOK_FAILURE_MIN: [u64; 3] = [2, 1, 295];

/// hyprlayer's bar replaces codex's footer; only `N% context left` remains, which no key hides.
/// TUI-side only: on an embedded launch any `-c` adds a startup warning to the footer instead.
pub const CODEX_REMOTE_FOOTER: [&str; 4] = [
    "-c",
    "tui.status_line=[]",
    "-c",
    "tui.keymap.composer.toggle_shortcuts=[]",
];

pub fn codex_hook_args(ctl: &Path) -> Option<Vec<String>> {
    let ctl = codex_invoke(ctl.to_str()?);
    CODEX_HOOK_EVENTS
        .iter()
        .map(|event| {
            let command = toml_literal(&format!("{ctl} hook codex {event}"))?;
            Some([
                "-c".to_string(),
                format!("hooks.{event}=[{{hooks=[{{type='command',command={command}}}]}}]"),
            ])
        })
        .collect::<Option<Vec<_>>>()
        .map(|pairs| pairs.into_iter().flatten().collect())
}

// WHY: keeps `"` out of `-c` argv because Windows PowerShell 5.1 strips it; falls back to
// multi-line literal strings (`'''...'''`) when a shell-quoted value contains `'`.
pub fn toml_literal(value: &str) -> Option<String> {
    if value
        .chars()
        .any(|c| matches!(c, '\0'..='\x08' | '\n'..='\x1f' | '\x7f'))
        || (cfg!(windows) && value.contains('"'))
    {
        return None;
    }
    if !value.contains('\'') {
        return Some(format!("'{value}'"));
    }
    (!value.contains("'''") && !value.starts_with("''") && !value.ends_with('\''))
        .then(|| format!("'''{value}'''"))
}

/// Runs the TUI with a server of its own, which inherits the launch's env: opencode's default
/// background service is shared, and started without this launch's identity, config or plugin.
pub const OPENCODE_STANDALONE: &str = "--standalone";

/// The plugin opencode loads from a directory, as a package with its entry point.
pub const OPENCODE_PLUGIN_PACKAGE: &str =
    r#"{"name":"hyprlayer","version":"1.0.0","type":"module","main":"index.js"}"#;

/// The plugin's `index.js`, running `<ctl> hook opencode` for each event it forwards.
pub fn opencode_plugin(ctl: &Path) -> String {
    let ctl = serde_json::Value::from(ctl.to_string_lossy()).to_string();
    include_str!("opencode_plugin.js").replace("__HYPRLAYER_CTL__", &ctl)
}

/// `OPENCODE_CONFIG_CONTENT`, which opencode merges over the user's own config: the plugin's
/// directory, the `hyprlayer` MCP server and a spawned agent's permission rules (appended last,
/// so they come after every rule of the user's), added to whatever content the env already set.
pub fn opencode_config_content(
    existing: Option<&str>,
    plugin_dir: &Path,
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
    permissions: Vec<serde_json::Value>,
) -> String {
    let mut config = existing
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if !permissions.is_empty() {
        let listed = &mut config["permissions"];
        if !listed.is_array() {
            *listed = serde_json::json!([]);
        }
        if let Some(list) = listed.as_array_mut() {
            list.extend(permissions);
        }
    }
    let environment: serde_json::Map<String, serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    let command = [ctl.to_string_lossy().into_owned(), "mcp".into()]
        .into_iter()
        .chain(read_only.then(|| "--read-only".to_string()))
        .collect::<Vec<_>>();
    let plugins = &mut config["plugins"];
    if !plugins.is_array() {
        *plugins = serde_json::json!([]);
    }
    if let Some(list) = plugins.as_array_mut() {
        list.push(plugin_dir.to_string_lossy().into_owned().into());
    }
    let mcp = &mut config["mcp"];
    if !mcp.is_object() {
        *mcp = serde_json::json!({});
    }
    mcp[MCP_SERVER] = serde_json::json!({
        "type": "local",
        "command": command,
        "environment": environment,
    });
    config.to_string()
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

/// Antigravity's `.agents/mcp_config.json` for the `hyprlayer` stdio MCP server.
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

/// Antigravity's `.agents/hooks.json`: lifecycle hooks using `agy`'s camelCase hook contract.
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

/// Antigravity's `--settings` JSON: wraps `statusLine` (preserving any user statusLine config),
/// merges read-tool MCP allow rules with user permissions, turns the feedback survey off, and
/// enforces non-bypass permission mode.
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
            .any(|rule| crate::antigravity::guard::agy_mcp_rule_matches(rule, MCP_SERVER, tool));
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

/// Antigravity runs hook and statusLine commands via `sh -c` on Unix and `cmd /c` on Windows.
fn quoted_antigravity_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        format!("\"{}\"", ctl.replace('"', "\"\""))
    } else {
        sh_quote(&ctl)
    }
}
