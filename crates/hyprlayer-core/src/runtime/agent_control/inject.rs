//! What a launch injects so an engine reports back and reaches the `hyprlayer` MCP server.

use std::path::Path;

use crate::runtime::terminals::sh_quote;
use hyprlayer_models::PermissionMode;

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

const HOOK_TIMEOUT_SECS: u32 = 5;
/// Above the face's 90 s budget for the server's create plus its local fallback.
const WORKTREE_CREATE_TIMEOUT_SECS: u32 = 120;
/// The hook holds claude's permission ask open for a spawner's decision; claude keeps its dialog
/// up meanwhile, and a person's answer there moves on at once.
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

/// claude permission rules naming every read tool of the `hyprlayer` server.
pub fn mcp_allow_rules() -> Vec<String> {
    READ_TOOLS
        .iter()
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

/// claude's `--settings` JSON: `<ctl> hook claude <Event>` for every event, the statusLine face, and the read tools allowed.
pub fn claude_settings(ctl: &Path) -> serde_json::Value {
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
    serde_json::json!({
        "hooks": hooks,
        "statusLine": status_line,
        "permissions": { "allow": mcp_allow_rules() },
    })
}

pub fn lead_guard_hooks(ctl: &Path, checkout: &str) -> serde_json::Value {
    let command = format!("{} lead-guard {}", quoted_ctl(ctl), sh_quote(checkout));
    serde_json::json!({ "PreToolUse": [{
        "matcher": "Bash|Edit|Write|NotebookEdit",
        "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS, "onFailure": "block" }],
    }] })
}

pub fn codex_lead_guard_command(ctl: &Path, checkout: &str) -> String {
    #[cfg(windows)]
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    #[cfg(not(windows))]
    let quote = sh_quote;
    #[cfg(windows)]
    let invoke = "& ";
    #[cfg(not(windows))]
    let invoke = "";
    format!(
        "{invoke}{} lead-guard {} --codex",
        quote(&ctl.to_string_lossy()),
        quote(checkout)
    )
}

/// claude runs hooks and the statusLine through Git Bash on Windows, and `sh` elsewhere.
fn quoted_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        sh_quote(&msys_program(&ctl))
    } else {
        sh_quote(&ctl)
    }
}

/// Double-quoted, bash turns `\\server` into `\server`; MSYS runs `C:/…` and `//server/share/…`.
fn msys_program(path: &str) -> String {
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

/// codex's `-c hooks.<Event>=…` pairs; `None` when the ctl path can't ride bare in a hook command.
pub fn codex_hook_args(ctl: &Path) -> Option<Vec<String>> {
    let ctl = ctl.to_str()?;
    // codex runs the hook command through a shell, unquoted, so globs would expand too.
    if ctl
        .chars()
        .any(|c| c.is_whitespace() || "$`\";&|<>()*?[".contains(c))
    {
        return None;
    }
    let mut args = Vec::with_capacity(CODEX_HOOK_EVENTS.len() * 2);
    for event in CODEX_HOOK_EVENTS {
        let command = toml_literal(&format!("{ctl} hook codex {event}"))?;
        args.push("-c".to_string());
        args.push(format!(
            "hooks.{event}=[{{hooks=[{{type='command',command={command}}}]}}]"
        ));
    }
    Some(args)
}

/// A TOML literal string, which keeps `"` out of argv (Windows PowerShell 5.1 strips it).
pub fn toml_literal(value: &str) -> Option<String> {
    (!value.contains(['\'', '\n', '\r'])).then(|| format!("'{value}'"))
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

/// What a spawned opencode may run unasked in its spawner's mode. opencode runs its shell and
/// edits without asking unless a config says so, so a child would run above its spawner.
fn opencode_permissions(mode: PermissionMode) -> &'static [(&'static str, &'static str)] {
    match mode {
        PermissionMode::Plan => &[("bash", "ask"), ("edit", "deny")],
        PermissionMode::DontAsk => &[("bash", "deny"), ("edit", "deny")],
        PermissionMode::Default => &[("bash", "ask"), ("edit", "ask")],
        PermissionMode::AcceptEdits => &[("bash", "ask"), ("edit", "allow")],
        PermissionMode::Auto | PermissionMode::BypassPermissions => &[],
    }
}

fn strictness(action: &str) -> Option<u8> {
    match action {
        "allow" => Some(0),
        "ask" => Some(1),
        "deny" => Some(2),
        _ => None,
    }
}

/// The mode's permissions over whatever the content already sets: the stricter action of a
/// tool's two wins, and a rule of the content's own that isn't one action (patterns) stays.
fn merge_permissions(config: &mut serde_json::Value, mode: PermissionMode) {
    let rules = opencode_permissions(mode);
    if rules.is_empty() {
        return;
    }
    let permission = &mut config["permission"];
    if !permission.is_object() {
        if !permission.is_null() {
            return;
        }
        *permission = serde_json::json!({});
    }
    for (tool, action) in rules {
        let set = &mut permission[*tool];
        let stricter = match set.as_str().and_then(strictness) {
            Some(now) => strictness(action).is_some_and(|mine| mine > now),
            None => set.is_null(),
        };
        if stricter {
            *set = (*action).into();
        }
    }
}

/// `OPENCODE_CONFIG_CONTENT`, which opencode merges over the user's own config: the plugin's
/// directory, the `hyprlayer` MCP server and a spawned agent's permissions (`spawned`, its
/// spawner's mode), added to whatever content the env already set.
pub fn opencode_config_content(
    existing: Option<&str>,
    plugin_dir: &Path,
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
    spawned: Option<PermissionMode>,
) -> String {
    let mut config = existing
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(mode) = spawned {
        merge_permissions(&mut config, mode);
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

/// Antigravity permission allow rules naming every read tool of the `hyprlayer` MCP server.
pub fn antigravity_mcp_allow_rules() -> Vec<String> {
    READ_TOOLS
        .iter()
        .map(|tool| format!("mcp({MCP_SERVER}/{tool})"))
        .collect()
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
/// `PreToolUse` is omitted because `agy` requires an explicit permission `decision` on stdout and
/// logs an error on empty `{}`; `PostToolUse`, `statusLine` and screen watching cover tool state.
pub fn antigravity_hooks(ctl: &Path) -> serde_json::Value {
    let ctl = quoted_antigravity_ctl(ctl);
    let handler = |event: &str| {
        serde_json::json!({
            "type": "command",
            "command": format!("{ctl} hook antigravity {event}"),
            "timeout": HOOK_TIMEOUT_SECS,
        })
    };
    serde_json::json!({
        "hyprlayer": {
            "SessionStart": [handler("SessionStart")],
            "PreInvocation": [handler("PreInvocation")],
            "PostToolUse": [{ "matcher": "*", "hooks": [handler("PostToolUse")] }],
            "Stop": [handler("Stop")],
        }
    })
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
    let mut allow: Vec<String> = permissions
        .get("allow")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    for rule in antigravity_mcp_allow_rules() {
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
    // Its feedback survey covers the input box, and no one is there to fill it in.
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
