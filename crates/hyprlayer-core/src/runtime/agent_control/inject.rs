//! What a launch injects so an engine reports back and reaches the `hyprlayer` MCP server.

/// The oldest codex every injected flag was probed on.
pub const CODEX_HOOKS_MIN: [u64; 3] = [0, 164, 0];
pub const CODEX_LEAD_MIN: [u64; 3] = [0, 174, 0];

pub use crate::mcp_tools::{
    ACTION_TOOLS, MCP_SERVER, READ_TOOLS, all_mcp_tools, is_hyprlayer_mcp_tool, is_mcp_tool,
    mcp_allow_rules,
};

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
