//! `engineState.ts`: an unhooked PTY agent's state, read from the foot of its screen.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// `QUIET_MS`: output stopped this long reads as the agent waiting.
pub const QUIET: Duration = Duration::from_millis(700);
const FOOT_LINES: usize = 14;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentState {
    Working,
    Blocked,
    Done,
    #[default]
    Idle,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

const CONTEXT_LINES: usize = 2;

static BLOCKED: LazyLock<Vec<(&str, Vec<Regex>)>> = LazyLock::new(|| {
    vec![
        (
            "claude-code",
            vec![
                re(r"(?i)do you want to (proceed|continue|make|create|run|allow|apply)"),
                re(r"(?i)❯?\s*1\.\s*yes\b"),
                re(r"(?i)press\s+enter\s+to\s+(continue|confirm)"),
                re(r"(?i)would you like to proceed\??"),
            ],
        ),
        (
            "codex",
            vec![
                re(r"(?i)approve (this )?(shell )?command"),
                re(r"(?i)allow (this )?command"),
                re(r"(?i)run this command\??"),
                re(r"(?im)\ballow\b.*\?\s*$"),
            ],
        ),
        (
            "gemini",
            vec![
                re(r"(?i)apply this change\??"),
                re(r"(?i)waiting for (your )?(confirmation|approval)"),
                re(r"(?i)do you approve\??"),
            ],
        ),
    ]
});

static GENERIC_BLOCKED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(r"(?i)\(\s*y\s*/\s*n\s*\)"),
        re(r"(?i)\[\s*y\s*/\s*n\s*\]"),
        re(r"(?i)\(\s*yes\s*/\s*no\s*\)"),
        re(r"(?i)\by/n\b"),
    ]
});

static READY_PROMPT: LazyLock<Regex> = LazyLock::new(|| re(r"[$%#❯➜»>]\s*$"));

/// `foot`: the last 14 non-trailing-blank lines, each right-trimmed.
fn foot(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').map(str::trim_end).collect();
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(0, |i| i + 1);
    lines[end.saturating_sub(FOOT_LINES)..end].join("\n")
}

fn matches_blocked(engine: &str, foot: &str) -> bool {
    let own = BLOCKED
        .iter()
        .find(|(id, _)| *id == engine)
        .is_some_and(|(_, res)| res.iter().any(|re| re.is_match(foot)));
    let lines: Vec<&str> = foot.split('\n').collect();
    let last_two = lines[lines.len().saturating_sub(2)..].join("\n");
    own || GENERIC_BLOCKED.iter().any(|re| re.is_match(&last_two))
}

pub fn asked(screen: &str) -> String {
    let foot = foot(screen);
    let lines: Vec<&str> = (foot.lines())
        .map(|l| {
            l.trim_matches(|c: char| c.is_whitespace() || ('\u{2500}'..='\u{257f}').contains(&c))
        })
        .filter(|l| !l.is_empty())
        .collect();
    let Some(at) = lines.iter().rposition(|l| l.ends_with('?')) else {
        return String::new();
    };
    lines[at.saturating_sub(CONTEXT_LINES)..=at].join(" · ")
}

/// `detectState`.
pub fn detect(engine: &str, screen: &str, quiet: bool, prev: AgentState) -> AgentState {
    let foot = foot(screen);
    if matches_blocked(engine, &foot) {
        return AgentState::Blocked;
    }
    if !quiet {
        return AgentState::Working;
    }
    let last = foot.rsplit('\n').next().unwrap_or_default().trim();
    if last.chars().count() <= 80 && last.ends_with('?') && !READY_PROMPT.is_match(last) {
        return AgentState::Blocked;
    }
    match prev {
        AgentState::Working | AgentState::Blocked | AgentState::Done => AgentState::Done,
        AgentState::Idle => AgentState::Idle,
    }
}
