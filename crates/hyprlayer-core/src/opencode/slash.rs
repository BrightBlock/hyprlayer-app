use crate::slash::Action::*;
use crate::slash::{Builtin, Protocol, SlashCommands, aka, cmd};

const BUILTINS: &[Builtin] = &[
    cmd("clear", "Clear session", Clear),
    cmd("compact", "Compact session", Protocol(Protocol::Compact)),
    cmd("goal", "keep working until an objective is met", Goal),
    cmd("init", "guided AGENTS.md setup", Passthrough),
    aka("models", &["model"], "Switch model", Model),
    cmd("new", "New session", Clear),
    cmd(
        "review",
        "review changes [commit|branch|pr], defaults to uncommitted",
        Passthrough,
    ),
    cmd("undo", "Undo previous message", Rewind),
    aka(
        "variants",
        &["thinking", "effort"],
        "Switch model variant",
        Effort,
    ),
];

const TERMINAL: &[&str] = &[
    "agents",
    "auth",
    "btw",
    "cd",
    "connect",
    "continue",
    "copy",
    "debug",
    "diff",
    "editor",
    "exit",
    "export",
    "find",
    "fork",
    "help",
    "highlights",
    "login",
    "mcps",
    "open",
    "pair",
    "plugins",
    "project",
    "projects",
    "q",
    "quit",
    "redo",
    "reload",
    "rename",
    "restart",
    "resume",
    "sessions",
    "settings",
    "skills",
    "stats",
    "status",
    "terminal",
    "themes",
    "timeline",
    "update",
    "usage",
    "web",
    "worktrees",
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
