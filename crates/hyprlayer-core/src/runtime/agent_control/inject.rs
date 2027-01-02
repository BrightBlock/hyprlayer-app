//! What a launch injects so an engine reports back and reaches the `hyprlayer` MCP server.

use std::path::Path;

use crate::process::sh_quote;

/// The oldest codex every injected flag was probed on.
pub const CODEX_HOOKS_MIN: [u64; 3] = [0, 164, 0];
pub const CODEX_LEAD_MIN: [u64; 3] = [0, 174, 0];

const HOOK_TIMEOUT_SECS: u32 = 5;

pub use crate::mcp_tools::{
    ACTION_TOOLS, MCP_SERVER, READ_TOOLS, all_mcp_tools, is_hyprlayer_mcp_tool, is_mcp_tool,
    mcp_allow_rules,
};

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

use crate::process::sh_quoted_ctl as quoted_ctl;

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

// WHY: keeps `"` out of `-c` argv because Windows PowerShell 5.1 strips it; falls back to
// multi-line literal strings (`'''...'''`) when a shell-quoted value contains `'`.
pub use crate::shell::toml_literal;
