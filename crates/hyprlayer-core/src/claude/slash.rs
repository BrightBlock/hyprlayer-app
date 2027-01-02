use crate::slash::Action::*;
use crate::slash::{Builtin, SlashCommands, aka, cmd};

const BUILTINS: &[Builtin] = &[
    aka(
        "clear",
        &["new", "reset"],
        "Clear conversation history and free up context",
        Clear,
    ),
    cmd(
        "compact",
        "Clear conversation history but keep a summary in context",
        Passthrough,
    ),
    cmd("context", "Visualize current context usage", Passthrough),
    cmd("effort", "Set the effort level for the model", Effort),
    cmd("goal", "Set a goal to keep working toward", Goal),
    cmd(
        "init",
        "Initialize a CLAUDE.md file with codebase documentation",
        Passthrough,
    ),
    cmd("model", "Set the AI model for Claude Code", Model),
    aka(
        "permissions",
        &["allowed-tools"],
        "Manage allow & deny tool permission rules",
        Permissions,
    ),
    cmd("plan", "Enable plan mode", Plan),
    cmd("review", "Review a pull request", Passthrough),
    aka(
        "rewind",
        &["checkpoint", "undo"],
        "Restore the conversation to the last prompt",
        Rewind,
    ),
    cmd(
        "security-review",
        "Complete a security review of the pending changes on the current branch",
        Passthrough,
    ),
    aka(
        "usage",
        &["cost", "stats"],
        "Show plan usage limits and session cost",
        Passthrough,
    ),
];

const TERMINAL: &[&str] = &[
    "add-dir",
    "agents",
    "background",
    "bashes",
    "branch",
    "btw",
    "bug",
    "changelog",
    "chrome",
    "config",
    "continue",
    "copy",
    "desktop",
    "diff",
    "exit",
    "export",
    "feedback",
    "fork",
    "help",
    "hooks",
    "ide",
    "keybindings",
    "login",
    "logout",
    "memory",
    "mobile",
    "plugin",
    "privacy-settings",
    "quit",
    "release-notes",
    "remote-control",
    "resume",
    "sandbox",
    "settings",
    "skills",
    "status",
    "statusline",
    "tasks",
    "teleport",
    "terminal-setup",
    "theme",
    "tui",
    "upgrade",
    "vim",
    "voice",
];

fn own_turn(_text: &str, _has_prompt_name: bool) -> bool {
    false
}

pub static SLASH: SlashCommands = SlashCommands {
    builtins: BUILTINS,
    terminal_only: TERMINAL,
    own_turn,
    builtin_holds_turn: false,
};
