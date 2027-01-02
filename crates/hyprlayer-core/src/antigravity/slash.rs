use crate::slash::Action::*;
use crate::slash::{Builtin, SlashCommands, aka, cmd};

const BUILTINS: &[Builtin] = &[
    aka(
        "clear",
        &["new"],
        "Start a new conversation and clear history",
        Clear,
    ),
    cmd(
        "compact",
        "Summarize conversation to free up context",
        Passthrough,
    ),
    cmd("effort", "Set the effort level for the model", Effort),
    cmd("goal", "Set a goal to keep working toward", Goal),
    cmd("model", "Set the AI model for Antigravity", Model),
    cmd(
        "permissions",
        "Choose what Antigravity is allowed to do",
        Permissions,
    ),
    cmd("plan", "Switch to Plan mode", Plan),
    cmd(
        "rewind",
        "Restore the conversation to the last prompt",
        Rewind,
    ),
    cmd("usage", "Show usage limits and session stats", Passthrough),
];

const TERMINAL: &[&str] = &[
    "agent",
    "agents",
    "agentview",
    "artifact",
    "changelog",
    "config",
    "conversations",
    "copy",
    "exit",
    "help",
    "hooks",
    "login",
    "logout",
    "mcp",
    "plugin",
    "plugins",
    "quit",
    "remote-control",
    "resume",
    "schedule",
    "server",
    "settings",
    "skills",
    "status",
    "theme",
    "update",
];

// WHY: agy is only known to run a `/` command that opens a turn.
fn own_turn(text: &str, _has_prompt_name: bool) -> bool {
    text.trim_start().starts_with('/')
}

pub static SLASH: SlashCommands = SlashCommands {
    builtins: BUILTINS,
    terminal_only: TERMINAL,
    own_turn,
    builtin_holds_turn: true,
};
