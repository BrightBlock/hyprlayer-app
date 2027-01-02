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

const HOOK_TIMEOUT_SECS: u32 = 5;
/// Above the face's 90 s budget for the server's create plus its local fallback.
const WORKTREE_CREATE_TIMEOUT_SECS: u32 = 120;
const PERMISSION_HOLD_TIMEOUT_SECS: u32 = 600;

/// Above the 600 s cap on a wait, so codex never cuts one short.
const MCP_TOOL_TIMEOUT_SECS: u32 = 610;

pub use crate::antigravity::inject::{
    ANTIGRAVITY_LEAD_MIN, ANTIGRAVITY_PRETOOL_MIN, antigravity_acp_mcp_server, antigravity_hooks,
    antigravity_mcp_allow_rules, antigravity_mcp_config, antigravity_settings,
};
pub use crate::mcp_tools::{
    ACTION_TOOLS, MCP_SERVER, READ_TOOLS, all_mcp_tools, is_hyprlayer_mcp_tool, is_mcp_tool,
};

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
