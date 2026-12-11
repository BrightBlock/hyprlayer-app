//! Each harness's built-in slash commands, as its own TUI names them, and what native chat does
//! with one: the harness runs it from the text, its driver maps it to a protocol call, or the app
//! runs its own equivalent. Commands only a terminal can show are listed so a send of one is
//! refused rather than handed to the model as text.

use hyprlayer_models::Harness;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The harness reads the command from the message text.
    Passthrough,
    /// The driver turns the message into a protocol call.
    Protocol(Protocol),
    /// End this session and start over in the same tab.
    Clear,
    Model,
    Effort,
    Permissions,
    Plan,
    /// Back to the last prompt, its text in the composer again.
    Rewind,
    /// The goal sheet, with the arguments as its objective.
    Goal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Compact,
    Review,
    Init,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    pub action: Action,
}

const fn cmd(name: &'static str, description: &'static str, action: Action) -> Builtin {
    Builtin {
        name,
        aliases: &[],
        description,
        action,
    }
}

const fn aka(
    name: &'static str,
    aliases: &'static [&'static str],
    description: &'static str,
    action: Action,
) -> Builtin {
    Builtin {
        name,
        aliases,
        description,
        action,
    }
}

use Action::*;

/// Claude Code 2.1.345's commands that `-p` stream-json mode runs, plus the TUI's pickers.
const CLAUDE: &[Builtin] = &[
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

/// Codex 0.174's TUI commands (`codex-rs/tui/src/slash_command.rs`) that native chat can run.
const CODEX: &[Builtin] = &[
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

/// OpenCode 2.5.1's TUI commands, with the server commands it runs through `/command`.
const OPENCODE: &[Builtin] = &[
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

const CLAUDE_TERMINAL: &[&str] = &[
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

const CODEX_TERMINAL: &[&str] = &[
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

const OPENCODE_TERMINAL: &[&str] = &[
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

pub fn builtins(harness: Harness) -> &'static [Builtin] {
    match harness {
        Harness::Claude => CLAUDE,
        Harness::Codex => CODEX,
        Harness::Opencode => OPENCODE,
    }
}

/// The built-in a typed name or alias runs.
pub fn find(harness: Harness, name: &str) -> Option<&'static Builtin> {
    builtins(harness)
        .iter()
        .find(|b| b.name == name || b.aliases.contains(&name))
}

/// A command the harness's TUI has that only a terminal can show.
pub fn terminal_only(harness: Harness, name: &str) -> bool {
    let names = match harness {
        Harness::Claude => CLAUDE_TERMINAL,
        Harness::Codex => CODEX_TERMINAL,
        Harness::Opencode => OPENCODE_TERMINAL,
    };
    names.contains(&name)
}

/// The harness's own name for the product, for messages about its commands.
pub fn tui_name(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "Claude Code",
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
    }
}

/// A message that is one `/name` and its arguments.
pub fn invocation(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    valid.then(|| (name, rest[end..].trim()))
}

/// The protocol call a driver makes for a message, and the arguments typed after the command.
pub fn protocol(harness: Harness, text: &str) -> Option<(Protocol, &str)> {
    let (name, args) = invocation(text)?;
    match find(harness, name)?.action {
        Action::Protocol(call) => Some((call, args)),
        _ => None,
    }
}

/// Codex's `/init` prompt (`codex-rs/tui/assets/prompt_for_init_command.md` at 0.174.0, Apache-2.0).
pub const CODEX_INIT_PROMPT: &str = include_str!("slash/codex_init.md");

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Harness; 3] = [Harness::Claude, Harness::Codex, Harness::Opencode];

    #[test]
    fn each_harness_lists_its_own_commands_only() {
        let names = |h| builtins(h).iter().map(|b| b.name).collect::<Vec<_>>();
        assert!(names(Harness::Claude).contains(&"security-review"));
        assert!(!names(Harness::Codex).contains(&"security-review"));
        assert!(!names(Harness::Opencode).contains(&"security-review"));
        assert!(names(Harness::Opencode).contains(&"variants"));
        assert!(!names(Harness::Claude).contains(&"variants"));
        assert!(names(Harness::Codex).contains(&"new"));
    }

    #[test]
    fn names_are_unique_sorted_and_never_terminal_only() {
        for h in ALL {
            let names: Vec<_> = builtins(h).iter().map(|b| b.name).collect();
            let mut sorted = names.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(names, sorted, "{h:?}");
            for b in builtins(h) {
                assert!(!b.description.is_empty());
                for name in std::iter::once(&b.name).chain(b.aliases) {
                    assert!(!terminal_only(h, name), "{h:?} /{name}");
                }
            }
        }
    }

    #[test]
    fn aliases_find_their_command() {
        assert_eq!(find(Harness::Claude, "cost").map(|b| b.name), Some("usage"));
        assert_eq!(find(Harness::Codex, "clear").map(|b| b.action), Some(Clear));
        assert_eq!(
            find(Harness::Opencode, "thinking").map(|b| b.action),
            Some(Effort)
        );
        assert!(find(Harness::Codex, "context").is_none());
    }

    #[test]
    fn terminal_only_commands_per_harness() {
        assert!(terminal_only(Harness::Claude, "vim"));
        assert!(terminal_only(Harness::Codex, "theme"));
        assert!(terminal_only(Harness::Opencode, "exit"));
        assert!(!terminal_only(Harness::Claude, "compact"));
    }

    #[test]
    fn invocation_reads_one_command_and_its_arguments() {
        assert_eq!(invocation("/compact"), Some(("compact", "")));
        assert_eq!(
            invocation("  /review  focus on auth \n"),
            Some(("review", "focus on auth"))
        );
        assert_eq!(
            invocation("/review\nline two"),
            Some(("review", "line two"))
        );
        assert_eq!(invocation("compact"), None);
        assert_eq!(invocation("/"), None);
        assert_eq!(invocation("/path/to/file"), None);
    }

    #[test]
    fn only_protocol_commands_reach_a_driver() {
        assert_eq!(
            protocol(Harness::Codex, "/review the auth flow"),
            Some((Protocol::Review, "the auth flow"))
        );
        assert_eq!(
            protocol(Harness::Codex, "/compact"),
            Some((Protocol::Compact, ""))
        );
        assert_eq!(
            protocol(Harness::Codex, "/init"),
            Some((Protocol::Init, ""))
        );
        assert_eq!(
            protocol(Harness::Opencode, "/compact"),
            Some((Protocol::Compact, ""))
        );
        assert_eq!(protocol(Harness::Opencode, "/init"), None);
        assert_eq!(protocol(Harness::Claude, "/compact"), None);
        assert_eq!(protocol(Harness::Codex, "/model"), None);
        assert_eq!(protocol(Harness::Codex, "please /compact"), None);
    }
}
