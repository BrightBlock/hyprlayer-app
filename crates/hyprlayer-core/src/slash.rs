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

pub const fn cmd(name: &'static str, description: &'static str, action: Action) -> Builtin {
    Builtin {
        name,
        aliases: &[],
        description,
        action,
    }
}

pub const fn aka(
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

#[derive(Debug, Clone, Copy)]
pub struct SlashCommands {
    pub builtins: &'static [Builtin],
    pub terminal_only: &'static [&'static str],
    pub own_turn: fn(&str, bool) -> bool,
}

impl SlashCommands {
    pub fn find(&self, name: &str) -> Option<&'static Builtin> {
        self.builtins
            .iter()
            .find(|b| b.name == name || b.aliases.contains(&name))
    }

    pub fn terminal_only(&self, name: &str) -> bool {
        self.terminal_only.contains(&name)
    }

    pub fn protocol<'a>(&self, text: &'a str) -> Option<(Protocol, &'a str)> {
        let (name, args) = invocation(text)?;
        match self.find(name)?.action {
            Action::Protocol(call) => Some((call, args)),
            _ => None,
        }
    }

    pub fn instructs(&self, text: &str) -> bool {
        let answered = invocation(text)
            .filter(|_| text.starts_with('/'))
            .and_then(|(name, _)| self.find(name))
            .is_some_and(|builtin| matches!(builtin.name, "compact" | "context" | "usage"));
        !answered && !crate::pipeline::from_hyprlayer(text)
    }
}

pub fn builtins(table: &SlashCommands) -> &'static [Builtin] {
    table.builtins
}

/// The built-in a typed name or alias runs.
pub fn find(table: &SlashCommands, name: &str) -> Option<&'static Builtin> {
    table.find(name)
}

/// A command the harness's TUI has that only a terminal can show.
pub fn terminal_only(table: &SlashCommands, name: &str) -> bool {
    table.terminal_only(name)
}

/// The harness's own name for the product, for messages about its commands.
pub fn tui_name(harness: Harness) -> &'static str {
    harness.terminal_name()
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
pub fn protocol<'a>(table: &SlashCommands, text: &'a str) -> Option<(Protocol, &'a str)> {
    table.protocol(text)
}

pub fn instructs(table: &SlashCommands, text: &str) -> bool {
    table.instructs(text)
}
