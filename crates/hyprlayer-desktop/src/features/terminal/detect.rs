//! `engineState.ts`: an unhooked PTY agent's state, read from the tail of its output.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// `QUIET_MS`: output stopped this long reads as the agent waiting.
pub const QUIET: Duration = Duration::from_millis(700);
/// `TAIL_CAP`, in chars.
const TAIL_CAP: usize = 4000;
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

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"[\x1b\x{9b}][\[\]()#;?]*(?:(?:[a-zA-Z\d]*(?:;[a-zA-Z\d]*)*)?\x07|(?:\d{1,4}(?:;\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~])",
    )
});
/// Frames place rows by cursor moves, not newlines.
static ROW_MOVE: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b\[\d*(?:;\d*)?[HfdBE]"));
static OTHER_CTRL: LazyLock<Regex> = LazyLock::new(|| re(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]"));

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

/// `stripAnsi`.
pub fn strip_ansi(input: &str) -> String {
    let rows = ROW_MOVE.replace_all(input, "\n");
    let plain = ANSI.replace_all(&rows, "");
    let lines = plain.replace("\r\n", "\n").replace('\r', "\n");
    OTHER_CTRL.replace_all(&lines, "").into_owned()
}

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

/// `detectState`.
pub fn detect(engine: &str, tail: &str, quiet: bool, prev: AgentState) -> AgentState {
    let foot = foot(tail);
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

/// The output a view has read, as `agentRuntime.ts`'s runtime keeps it.
#[derive(Default)]
pub struct Tail {
    text: String,
    /// A UTF-8 sequence split across chunks, held for the next.
    partial: Vec<u8>,
    pub state: AgentState,
}

impl Tail {
    /// Buffers raw output bytes; call `flush` once per batch to strip ANSI and trim.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
    }

    pub fn discard_pending(&mut self) {
        self.partial.clear();
    }

    pub fn flush(&mut self) {
        if self.partial.is_empty() {
            return;
        }
        let mut buf = std::mem::take(&mut self.partial);
        let valid = match std::str::from_utf8(&buf) {
            Ok(_) => buf.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => buf.len(),
        };
        self.partial = buf.split_off(valid);
        if buf.is_empty() {
            return;
        }
        self.text
            .push_str(&strip_ansi(&String::from_utf8_lossy(&buf)));
        let excess = self.text.chars().count().saturating_sub(TAIL_CAP);
        if let Some((at, _)) = self.text.char_indices().nth(excess) {
            self.text.drain(..at);
        }
    }

    /// Recomputes the state; whether it changed.
    pub fn settle(&mut self, engine: &str, quiet: bool) -> bool {
        let next = detect(engine, &self.text, quiet, self.state);
        std::mem::replace(&mut self.state, next) != next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_push_bytes_and_flush_handles_split_utf8_and_ansi() {
        let mut tail = Tail::default();
        // Split a 3-byte UTF-8 char ('❯' = E2 9D AF) and an ANSI SGR sequence across chunks.
        tail.push_bytes(b"\x1b[32mDo you want to ");
        tail.push_bytes(b"proceed?\x1b[");
        tail.push_bytes(b"0m\r\n\xe2\x9d");
        tail.push_bytes(b"\xaf 1. Yes");
        tail.flush();

        assert!(tail.settle("claude-code", false));
        assert_eq!(tail.state, AgentState::Blocked);
    }

    #[test]
    fn incomplete_trailing_utf8_survives_across_flushes() {
        let mut tail = Tail::default();
        tail.push_bytes(b"working \xe2\x9d");
        tail.flush();
        assert!(tail.settle("claude-code", false));
        assert_eq!(tail.state, AgentState::Working);

        tail.push_bytes(b"\xaf 1. Yes");
        tail.flush();
        assert!(tail.settle("claude-code", false));
        assert_eq!(tail.state, AgentState::Blocked);
    }
}
