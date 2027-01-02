use crate::slash::Action::*;
use crate::slash::{Builtin, Protocol, SlashCommands, aka, cmd};

const BUILTINS: &[Builtin] = &[
    cmd(
        "compact",
        "summarize conversation to prevent hitting the context limit",
        Protocol(Protocol::Compact),
    ),
    cmd("goal", "set or view the goal for a long-running task", Goal),
    cmd(
        "init",
        "create an AGENTS.md file with instructions for Codex",
        Protocol(Protocol::Init),
    ),
    cmd(
        "model",
        "choose what model and reasoning effort to use",
        Model,
    ),
    aka(
        "new",
        &["clear"],
        "start a new chat during a conversation",
        Clear,
    ),
    cmd(
        "permissions",
        "choose what Codex is allowed to do",
        Permissions,
    ),
    cmd("plan", "switch to Plan mode", Plan),
    cmd(
        "review",
        "review my current changes and find issues",
        Protocol(Protocol::Review),
    ),
];

const TERMINAL: &[&str] = &[
    "agents",
    "app",
    "approve",
    "apps",
    "archive",
    "btw",
    "cd",
    "clean",
    "config",
    "copy",
    "cwd",
    "daemon",
    "daybreak",
    "debug-config",
    "delete",
    "diff",
    "exit",
    "experimental",
    "export",
    "feedback",
    "fork",
    "hooks",
    "ide",
    "import",
    "keymap",
    "logout",
    "mcp",
    "memories",
    "mention",
    "pet",
    "pets",
    "plugins",
    "presets",
    "ps",
    "pwd",
    "quit",
    "raw",
    "rc",
    "recap",
    "remote",
    "rename",
    "resume",
    "rollout",
    "setup-default-sandbox",
    "side",
    "skills",
    "status",
    "statusline",
    "stop",
    "subagents",
    "theme",
    "title",
    "tui",
    "usage",
    "vim",
    "voice",
    "warnings",
    "worktree",
];

// WHY: codex declines its own slash commands during a turn, and a message sent after one would join that turn.
fn own_turn(text: &str, has_prompt_name: bool) -> bool {
    !has_prompt_name && SLASH.protocol(text).is_some()
}

pub static SLASH: SlashCommands = SlashCommands {
    builtins: BUILTINS,
    terminal_only: TERMINAL,
    own_turn,
    builtin_holds_turn: false,
};

// SPDX-License-Identifier: Apache-2.0
// Codex's `/init` prompt (`codex-rs/tui/assets/prompt_for_init_command.md` at 0.174.0).
pub const CODEX_INIT_PROMPT: &str = include_str!("codex_init.md");
