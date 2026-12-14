//! Antigravity screen classification, numbered-prompt parsing, fallback conversation-id capture,
//! and transcript reply extraction. Complements per-launch hooks and statusLine injection.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use hyprlayer_models::{AgentSignal, AgentTask, PtyAgentState, ScreenAsk};
use regex::Regex;

use super::pty_agents::ANTIGRAVITY_ENGINE;
use super::pty_controls::NumberedPrompt;
use crate::runtime::terminals::capture_antigravity;
use crate::runtime::HyprlayerRuntime;
use crate::store::now_ms;
use crate::terminal::PtySession;

static AGY_OPTION_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(>)?\s*(\d+)\.\s+(\S.*?)\s*$").expect("a valid antigravity option pattern")
});
/// An unnumbered menu row: `> ` on the highlighted one, two spaces on the rest.
static AGY_PLAIN_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(>| ) (\S.*?)\s*$").expect("a valid antigravity menu row pattern")
});

// Antigravity CLI 1.5.24's footer and menu text.
const BUSY_FOOTER: &str = "esc to cancel";
const EMPTY_FOOTER: &str = "? for shortcuts";
const MENU_KEYS: &str = "↑/↓ Navigate";
const COMPLETION_KEY: &str = "tab Complete";
const PERMISSION_TITLE: &str = "Requesting permission for:";
const QUESTION_PREFIX: &str = "Question ";
/// A background task's row, listed between the input box and the footer.
const TASK_ROW: &str = "● [";
const INTERRUPTED: &str = "Interrupted · What should Antigravity CLI do instead?";

/// One repaint arrives over many writes.
const COALESCE: Duration = Duration::from_millis(100);
/// How long a finished turn has to stay on screen before it counts.
const IDLE_HOLD: Duration = Duration::from_secs(1);
/// Retries for fallback brain-dir capture once a turn starts without hooks reporting an id.
const CAPTURE_TRIES: usize = 30;
const CAPTURE_POLL: Duration = Duration::from_millis(500);
const TURN_CAPTURE_SKEW_MS: f64 = 5000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Seen {
    Ready,
    /// Idle, with text in the input box.
    Drafting,
    Interrupted,
    Working,
    Permission,
    Question,
    /// Any other menu over the input box: folder trust, the feedback survey, a picker.
    Choice,
}

impl Seen {
    fn idle(self) -> bool {
        matches!(self, Self::Ready | Self::Drafting | Self::Interrupted)
    }
}

/// What the screen shows, and for a menu its options: `None` for a screen that shows neither the
/// input box nor a menu, such as one starting up or mid-repaint. Every reader of an agy prompt
/// (a message's refusal, `read_prompt`, `answer_prompt`, the watcher) reads it from here.
fn shown(rows: &[String]) -> Option<(Seen, Option<NumberedPrompt>)> {
    let kept: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .filter(|r| !r.is_empty())
        .collect();
    match input_box(&kept) {
        Some(seen) => Some((seen, None)),
        None => menu(rows).map(|(seen, prompt)| (seen, Some(prompt))),
    }
}

pub(super) fn classify(rows: &[String]) -> Option<Seen> {
    shown(rows).map(|(seen, _)| seen)
}

fn is_rule(row: &str) -> bool {
    row.starts_with("────")
}

/// The turn as the input box and the footer under it show it.
fn input_box(rows: &[&str]) -> Option<Seen> {
    let rules: Vec<usize> = (0..rows.len()).filter(|&i| is_rule(rows[i])).collect();
    let (top, bottom, footer) = rules.windows(2).rev().find_map(|pair| {
        let tail = &rows[pair[1] + 1..];
        let (footer, between) = match tail.split_last() {
            Some((footer, between)) => (Some(*footer), between),
            None => (None, tail),
        };
        let boxed = rows[pair[0] + 1].starts_with('>')
            && between
                .iter()
                .all(|r| is_rule(r) || r.trim_start().starts_with(TASK_ROW))
            && footer.is_none_or(|f| !f.contains(MENU_KEYS) && !f.contains(COMPLETION_KEY));
        boxed.then_some((pair[0], pair[1], footer))
    })?;
    if footer.is_some_and(|f| f.starts_with(BUSY_FOOTER)) {
        return Some(Seen::Working);
    }
    let interrupted = rows[..top].last().is_some_and(|r| r.contains(INTERRUPTED));
    match footer {
        Some(f) if f.starts_with(EMPTY_FOOTER) && interrupted => Some(Seen::Interrupted),
        Some(f) if f.starts_with(EMPTY_FOOTER) => Some(Seen::Ready),
        // A draft clears `? for shortcuts`; before the model loads, nothing else sits on the footer.
        Some(f) if f.starts_with(' ') => Some(Seen::Drafting),
        None if has_input_text(&rows[top + 1..bottom]) => Some(Seen::Drafting),
        _ => None,
    }
}

fn has_input_text(lines: &[&str]) -> bool {
    lines.len() > 1
        || lines
            .first()
            .is_some_and(|l| !l.trim_start_matches('>').trim().is_empty())
}

/// A permission, a question, or any other menu, by the title over its options.
fn menu_kind(text: &str) -> Seen {
    text.lines()
        .rev()
        .find_map(|line| {
            let line = line.trim();
            if line == PERMISSION_TITLE {
                Some(Seen::Permission)
            } else {
                line.strip_prefix(QUESTION_PREFIX)
                    .and_then(|rest| rest.split_once(": "))
                    .filter(|(count, _)| count.contains('/'))
                    .map(|_| Seen::Question)
            }
        })
        .unwrap_or(Seen::Choice)
}

/// Why a paste now would not land as a message of its own; `None` when it may go.
pub(super) fn paste_refusal(rows: &[String]) -> Option<&'static str> {
    match classify(rows) {
        Some(Seen::Ready | Seen::Interrupted | Seen::Working) => None,
        Some(Seen::Drafting) => {
            Some("the agent's input holds a person's draft, which a message would send")
        }
        Some(Seen::Permission | Seen::Question | Seen::Choice) => Some(
            "the agent is showing a prompt; read_prompt shows it and answer_prompt answers it",
        ),
        None => Some(
            "the agent's screen shows neither its input box nor a prompt yet; look with read_terminal",
        ),
    }
}

/// The input box is up with nothing over it, so Enter sends what it holds.
pub(super) fn composing(rows: &[String]) -> bool {
    classify(rows)
        .is_some_and(|seen| !matches!(seen, Seen::Permission | Seen::Question | Seen::Choice))
}

struct AgyOption {
    /// `None` on an unnumbered menu, whose options are counted from the top.
    number: Option<u32>,
    label: String,
    highlighted: bool,
}

fn agy_option_row(row: &str) -> Option<AgyOption> {
    match AGY_OPTION_ROW.captures(row) {
        Some(caps) => Some(AgyOption {
            number: Some(caps[2].parse().ok()?),
            label: caps[3].to_string(),
            highlighted: caps.get(1).is_some(),
        }),
        None => AGY_PLAIN_ROW.captures(row).map(|caps| AgyOption {
            number: None,
            label: caps[2].to_string(),
            highlighted: &caps[1] == ">",
        }),
    }
}

/// A wrapped label's rest, indented past an unnumbered menu's own two columns.
fn continues_label(row: &str) -> bool {
    row.starts_with("   ") && !row.trim().is_empty() && !AGY_OPTION_ROW.is_match(row)
}

/// The menu over agy's `↑/↓ Navigate` footer, numbered (`> 1. Yes`) or not (`> Yes, I trust this
/// folder`): its kind, the text over it up to a rule, and its options.
fn menu(rows: &[String]) -> Option<(Seen, NumberedPrompt)> {
    let rows: Vec<&str> = rows.iter().map(|r| r.trim_end()).collect();
    let keys = rows
        .iter()
        .rposition(|r| r.contains(MENU_KEYS) && !r.contains(COMPLETION_KEY))?;
    let end = rows[..keys].iter().rposition(|r| !r.is_empty())? + 1;
    let after = rows[..end]
        .iter()
        .rposition(|r| agy_option_row(r).is_none() && !continues_label(r))
        .map_or(0, |at| at + 1);
    let numbered = rows[after..end].iter().any(|r| AGY_OPTION_ROW.is_match(r));
    // The options start at the first one: what sits over it belongs to the prompt's text.
    let start = after
        + rows[after..end]
            .iter()
            .take_while(|r| match numbered {
                true => !AGY_OPTION_ROW.is_match(r),
                false => continues_label(r),
            })
            .count();
    let block = &rows[start..end];
    // A numbered menu's every other row, and an unnumbered one's deeper rows, wrap a label.
    let option = |row: &str| {
        agy_option_row(row).filter(|o| o.number.is_some() == numbered && !continues_label(row))
    };
    let (options, highlighted) = block.iter().fold(
        (Vec::<(u32, String)>::new(), None),
        |(mut options, lit), row| match (option(row), options.last_mut()) {
            (Some(o), _) => {
                let number = o.number.unwrap_or(options.len() as u32 + 1);
                let lit = lit.or(o.highlighted.then_some(number));
                options.push((number, o.label));
                (options, lit)
            }
            (None, Some((_, label))) => {
                label.push(' ');
                label.push_str(row.trim());
                (options, lit)
            }
            (None, None) => (options, lit),
        },
    );
    let well_formed = match numbered {
        true => options.first().is_some_and(|(n, _)| *n == 1),
        false => options.len() >= 2 && highlighted.is_some(),
    };
    if !well_formed {
        return None;
    }
    let top = rows[..start]
        .iter()
        .rposition(|r| is_rule(r))
        .map_or(0, |at| at + 1);
    let lines: Vec<&str> = rows[top..start].iter().map(|r| r.trim()).collect();
    let first = lines.iter().position(|l| !l.is_empty())?;
    let last = lines.iter().rposition(|l| !l.is_empty())?;
    let text = lines[first..=last].join("\n");
    Some((
        menu_kind(&text),
        NumberedPrompt {
            text,
            options,
            highlighted,
        },
    ))
}

/// The menu agy shows over its input box: a permission, a question, or any other choice.
pub(super) fn numbered_prompt(rows: &[String]) -> Option<NumberedPrompt> {
    shown(rows).and_then(|(_, prompt)| prompt)
}

/// A permission prompt approves a tool; any other menu is a question for whoever answers it.
pub(super) fn ask_kind(prompt: &NumberedPrompt) -> ScreenAsk {
    match menu_kind(&prompt.text) {
        Seen::Permission => ScreenAsk::Permission,
        _ => ScreenAsk::Question,
    }
}

/// Tool implied by an Antigravity permission prompt's question line (the last non-empty line of
/// `NumberedPrompt::text`). Unrecognized or generic prompts return `None` so callers fail closed.
pub(super) fn permission_tool(prompt_text: &str) -> Option<&'static str> {
    match prompt_text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .trim()
    {
        "Run this command?" => Some("Bash"),
        "Accept this file edit?" => Some("Edit"),
        "Allow creation of this file?" => Some("Write"),
        "Allow access to this URL?" => Some("WebFetch"),
        _ => None,
    }
}

/// Path to an Antigravity CLI conversation's compact transcript log.
pub fn brain_transcript_path(home: &Path, conversation_id: &str) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

struct ChunkedReader {
    paths: std::vec::IntoIter<PathBuf>,
    current: Option<std::fs::File>,
}

impl ChunkedReader {
    fn open_dir(dir: &Path) -> Option<Self> {
        let mut chunks: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            })
            .collect();
        if chunks.is_empty() {
            return None;
        }
        chunks.sort_by_key(|a| chunk_sort_key(a));
        Some(Self {
            paths: chunks.into_iter(),
            current: None,
        })
    }
}

fn chunk_sort_key(path: &Path) -> (bool, Option<u64>, String) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let num = path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<u64>().ok());
    (num.is_none(), num, name)
}

impl std::io::Read for ChunkedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(file) = self.current.as_mut() {
                let n = file.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                self.current = None;
            }
            let Some(next) = self.paths.next() else {
                return Ok(0);
            };
            self.current = Some(std::fs::File::open(next)?);
        }
    }
}

fn open_jsonl_reader(path: &Path) -> Option<Box<dyn std::io::Read>> {
    if path.is_dir() {
        return ChunkedReader::open_dir(path).map(|r| Box::new(r) as Box<dyn std::io::Read>);
    }
    if let Ok(file) = std::fs::File::open(path) {
        return Some(Box::new(file));
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        let chunks = path.parent()?.join("chunks").join("transcript");
        return ChunkedReader::open_dir(&chunks).map(|r| Box::new(r) as Box<dyn std::io::Read>);
    }
    None
}

fn open_full_transcript_reader(compact_path: &Path) -> Option<Box<dyn std::io::Read>> {
    let dir = compact_path.parent()?;
    [
        dir.join("chunks").join("transcript_full"),
        dir.join("transcript_full"),
        dir.join("transcript_full.jsonl"),
    ]
    .iter()
    .find_map(|p| open_jsonl_reader(p))
}

const TASK_LABEL_CHARS: usize = 80;
const BG_TASK_PREFIX: &str = "Tool is running as a background task with task id:";
const BG_TASK_DESC_PREFIX: &str = "Task Description:";
const SERVER_RESTART_STOPPED: &str = "All your subagents and background tasks have been stopped";

/// Extracts running background tasks listed under Antigravity's input box (e.g.
/// `● [12:12:43] cargo test running`, or a footer `· N task(s) · /tasks`).
pub(super) fn screen_pending_tasks(rows: &[String]) -> Vec<AgentTask> {
    let trimmed: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .filter(|r| !r.is_empty())
        .collect();
    let rules: Vec<usize> = (0..trimmed.len())
        .filter(|&i| is_rule(trimmed[i]))
        .collect();
    let Some((footer, between)) = rules.windows(2).rev().find_map(|pair| {
        let tail = &trimmed[pair[1] + 1..];
        let (footer, between) = match tail.split_last() {
            Some((footer, between)) => (Some(*footer), between),
            None => (None, tail),
        };
        let boxed = trimmed[pair[0] + 1].starts_with('>')
            && between
                .iter()
                .all(|r| is_rule(r) || r.trim_start().starts_with(TASK_ROW))
            && footer.is_none_or(|f| !f.contains(MENU_KEYS) && !f.contains(COMPLETION_KEY));
        boxed.then_some((footer, between))
    }) else {
        return Vec::new();
    };
    let tasks: Vec<AgentTask> = between
        .iter()
        .filter_map(|row| parse_screen_task_row(row))
        .collect();
    if !tasks.is_empty() {
        return tasks;
    }
    if footer.is_some_and(footer_has_tasks) {
        return vec![AgentTask {
            id: "screen:task".into(),
            label: String::new(),
        }];
    }
    Vec::new()
}

fn parse_screen_task_row(row: &str) -> Option<AgentTask> {
    let rest = row.trim().strip_prefix(TASK_ROW)?;
    let (_, after_bracket) = rest.split_once(']')?;
    let body = after_bracket.trim();
    let desc = body.strip_suffix(" running")?.trim();
    let label: String = desc.chars().take(TASK_LABEL_CHARS).collect();
    Some(AgentTask {
        id: format!("screen:{label}"),
        label,
    })
}

fn footer_has_tasks(footer: &str) -> bool {
    let Some((before, _)) = footer.split_once(" task(s)") else {
        return false;
    };
    before
        .split_whitespace()
        .next_back()
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|count| count > 0)
}

/// Reads both the latest turn's assistant reply and the currently pending background tasks from an
/// Antigravity `transcript.jsonl` (or chunked transcript directory) in a single pass.
/// Returns `None` only when the transcript cannot be opened.
pub fn transcript_stop_state(path: &Path) -> Option<(Option<String>, Vec<AgentTask>)> {
    let reader = open_jsonl_reader(path)?;
    let mut last: Option<(usize, String, bool)> = None;
    let mut pending: Vec<AgentTask> = Vec::new();
    for (idx, line) in std::io::BufReader::new(reader)
        .lines()
        .map_while(Result::ok)
        .enumerate()
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let kind = v.get("type").and_then(serde_json::Value::as_str);
        match kind {
            Some("USER_INPUT") => last = None,
            Some("PLANNER_RESPONSE")
                if v.get("source").and_then(serde_json::Value::as_str) == Some("MODEL") =>
            {
                if let Some(content) = v
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                {
                    let truncated = v
                        .get("truncated_fields")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|arr| arr.iter().any(|f| f.as_str() == Some("content")));
                    last = Some((idx, content.to_string(), truncated));
                }
            }
            Some("GENERIC") => fold_generic_task(&v, &mut pending),
            // agy wakes itself on one (a background task ended), starting a turn no one typed:
            // a reply from before it is an earlier turn's.
            Some("SYSTEM_MESSAGE") => {
                last = None;
                fold_system_task(&v, &mut pending);
            }
            _ => {}
        }
    }
    let reply = last.map(|(idx, content, truncated)| {
        if truncated {
            full_transcript_content(path, idx).unwrap_or(content)
        } else {
            content
        }
    });
    Some((reply, pending))
}

/// Open background task ids currently recorded in an Antigravity transcript on disk.
pub(crate) fn open_task_ids_from_transcript(path: &Path) -> Vec<String> {
    transcript_stop_state(path)
        .map(|(_, tasks)| tasks.into_iter().map(|t| t.id).collect())
        .unwrap_or_default()
}

fn fold_generic_task(v: &serde_json::Value, pending: &mut Vec<AgentTask>) {
    let Some(content) = v.get("content").and_then(serde_json::Value::as_str) else {
        return;
    };
    match v.get("status").and_then(serde_json::Value::as_str) {
        Some("RUNNING") => {
            let Some(id) = content.lines().find_map(|line| {
                line.trim_start()
                    .strip_prefix(BG_TASK_PREFIX)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }) else {
                return;
            };
            let label = content
                .lines()
                .find_map(|line| {
                    line.trim_start()
                        .strip_prefix(BG_TASK_DESC_PREFIX)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(|s| s.chars().take(TASK_LABEL_CHARS).collect::<String>())
                .unwrap_or_else(|| id.to_string());
            if !pending.iter().any(|t| t.id == id) {
                pending.push(AgentTask {
                    id: id.to_string(),
                    label,
                });
            }
        }
        Some("DONE") => {
            for line in content.lines() {
                if let Some(rest) = line.trim().strip_prefix("Task \"") {
                    if let Some((id, tail)) = rest.split_once('"') {
                        if matches!(tail.trim(), "cancelled." | "canceled.") {
                            pending.retain(|t| t.id != id);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn fold_system_task(v: &serde_json::Value, pending: &mut Vec<AgentTask>) {
    let Some(content) = v.get("content").and_then(serde_json::Value::as_str) else {
        return;
    };
    if content.contains(SERVER_RESTART_STOPPED) {
        pending.clear();
    }
    let mut rest = content;
    while let Some(at) = rest.find("Task id \"") {
        let after = &rest[at + "Task id \"".len()..];
        let Some((id, tail)) = after.split_once('"') else {
            break;
        };
        let tail_trimmed = tail.trim_start();
        if tail_trimmed.starts_with("finished")
            || tail_trimmed.starts_with("was canceled")
            || tail_trimmed.starts_with("was cancelled")
        {
            pending.retain(|t| t.id != id);
        }
        rest = tail;
    }
}

/// Reads the most recent assistant reply anywhere in an Antigravity transcript, even when a
/// subsequent `USER_INPUT` has not produced a reply yet (used to rebuild `lastReply` on load).
/// Falls back to the matching line in `transcript_full` (joined across chunk files if chunked)
/// when `content` was truncated.
pub fn latest_reply_from_transcript(path: &Path) -> Option<String> {
    let reader = open_jsonl_reader(path)?;
    let mut last: Option<(usize, String, bool)> = None;
    for (idx, line) in std::io::BufReader::new(reader)
        .lines()
        .map_while(Result::ok)
        .enumerate()
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(serde_json::Value::as_str) == Some("PLANNER_RESPONSE")
            && v.get("source").and_then(serde_json::Value::as_str) == Some("MODEL")
        {
            if let Some(content) = v
                .get("content")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                let truncated = v
                    .get("truncated_fields")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|f| f.as_str() == Some("content")));
                last = Some((idx, content.to_string(), truncated));
            }
        }
    }
    let (idx, content, truncated) = last?;
    if truncated {
        if let Some(full) = full_transcript_content(path, idx) {
            return Some(full);
        }
    }
    Some(content)
}

fn full_transcript_content(compact_path: &Path, line_index: usize) -> Option<String> {
    let reader = open_full_transcript_reader(compact_path)?;
    let line = std::io::BufReader::new(reader)
        .lines()
        .nth(line_index)?
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    v.get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

/// The hook events that take a launch from what was last seen to what shows now.
fn events(last: Option<Seen>, now: Seen) -> &'static [(&'static str, Option<&'static str>)] {
    match (last, now) {
        (None, seen) if seen.idle() => &[("SessionStart", None)],
        (Some(last), seen) if seen.idle() && last.idle() => &[],
        (_, Seen::Interrupted) => &[("Interrupt", None)],
        (_, Seen::Ready | Seen::Drafting) => &[("Stop", None)],
        (Some(Seen::Working), Seen::Working)
        | (Some(Seen::Permission), Seen::Permission)
        | (Some(Seen::Question), Seen::Question) => &[],
        (_, Seen::Working) => &[("UserPromptSubmit", None)],
        (_, Seen::Permission) => &[("PermissionRequest", None)],
        (_, Seen::Question) => &[("PreToolUse", Some("AskUserQuestion"))],
        (_, Seen::Choice) => &[],
    }
}

struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Reports what the launch's screen shows until its PTY ends.
pub(crate) fn watch(
    runtime: Weak<HyprlayerRuntime>,
    terminal_id: String,
    worktree: String,
    pty: Arc<PtySession>,
) {
    let screen = pty.screen();
    let mut reader = pty.subscribe();
    let launched_at = now_ms();
    drop(pty);
    // A menu of agy's own (folder trust, the survey, a picker) is no turn's: once it goes, the
    // screen is back to what it covered, so it must not read as that turn ending or starting.
    let seen_now = move || {
        let rows = screen.rows()?;
        let seen = classify(&rows).filter(|seen| *seen != Seen::Choice)?;
        Some((seen, rows))
    };
    tokio::spawn(async move {
        let mut last = None;
        let capturing = Arc::new(AtomicBool::new(false));
        while reader.skip().await {
            tokio::time::sleep(COALESCE).await;
            let Some((mut now, mut rows)) = seen_now() else {
                continue;
            };
            if now.idle() && last.is_some_and(|l: Seen| !l.idle()) {
                tokio::time::sleep(IDLE_HOLD).await;
                match seen_now().filter(|(again, _)| again.idle()) {
                    Some((again, again_rows)) => {
                        now = again;
                        rows = again_rows;
                    }
                    None => continue,
                }
            }
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            let current = rt.pty_agents.snapshot(&terminal_id);
            for &(event, tool) in events(last, now) {
                // If real hooks already transitioned the agent back to idle (with `lastReply`),
                // don't emit a duplicate synthetic `Stop` or `Interrupt`.
                if matches!(event, "Stop" | "Interrupt")
                    && current
                        .as_ref()
                        .is_some_and(|s| s.agent.state == PtyAgentState::Idle)
                {
                    continue;
                }
                let (last_assistant_message, pending_tasks) = if event == "Stop" {
                    let screen_tasks = screen_pending_tasks(&rows);
                    match current
                        .as_ref()
                        .and_then(|s| s.agent.provider_session_id.as_deref())
                    {
                        Some(sid) => {
                            let path = brain_transcript_path(&rt.environment.home_dir, sid);
                            match tokio::task::spawn_blocking(move || transcript_stop_state(&path))
                                .await
                                .ok()
                                .flatten()
                            {
                                Some((reply, tasks)) => {
                                    let tasks = if tasks.is_empty() {
                                        screen_tasks
                                    } else {
                                        tasks
                                    };
                                    (reply, Some(tasks))
                                }
                                None => (None, Some(screen_tasks)),
                            }
                        }
                        None => (None, Some(screen_tasks)),
                    }
                } else {
                    (None, None)
                };
                let tool_name = match event {
                    "PermissionRequest" => numbered_prompt(&rows)
                        .and_then(|p| permission_tool(&p.text))
                        .map(str::to_string),
                    _ => tool.map(str::to_string),
                };
                let signal = AgentSignal {
                    event: event.to_string(),
                    tool_name,
                    last_assistant_message,
                    pending_tasks,
                    ..Default::default()
                };
                rt.agent_control().report_pty_signal(&terminal_id, &signal);
            }
            if now == Seen::Working
                && current
                    .as_ref()
                    .is_some_and(|s| s.agent.provider_session_id.is_none())
                && !capturing.swap(true, Ordering::AcqRel)
            {
                let after_ms = (now_ms() - TURN_CAPTURE_SKEW_MS).max(launched_at);
                spawn_capture(
                    runtime.clone(),
                    terminal_id.clone(),
                    worktree.clone(),
                    after_ms,
                    Arc::clone(&capturing),
                );
            }
            last = Some(now);
        }
    });
}

/// Retries brain-directory capture after a turn starts, stopping as soon as hooks,
/// statusLine, or an atomic brain-directory claim supplies the conversation id.
fn spawn_capture(
    runtime: Weak<HyprlayerRuntime>,
    terminal_id: String,
    worktree: String,
    after_ms: f64,
    capturing: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let _guard = ClearOnDrop(capturing);
        for _ in 0..CAPTURE_TRIES {
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            let Some(snap) = rt.pty_agents.snapshot(&terminal_id) else {
                return;
            };
            if snap.agent.provider_session_id.is_some() {
                return;
            }
            let mut exclude = rt.pty_agents.known_provider_session_ids(ANTIGRAVITY_ENGINE);
            let home = rt.environment.home_dir.clone();
            let db = rt.db.clone();
            let wt = worktree.clone();
            let found = tokio::task::spawn_blocking(move || {
                if let Ok(rows) = db.pty_agents() {
                    exclude.extend(
                        rows.into_iter()
                            .filter(|r| r.engine_id == ANTIGRAVITY_ENGINE)
                            .filter_map(|r| r.provider_session_id),
                    );
                }
                capture_antigravity(&home, Some(&wt), after_ms, &exclude)
            })
            .await
            .ok()
            .flatten();
            if let Some(id) = found {
                if rt.pty_agents.claim_captured_session_id(&terminal_id, id) {
                    return;
                }
                // Lost a concurrent claim race or a hook filled our id; re-poll immediately.
                continue;
            }
            drop(rt);
            tokio::time::sleep(CAPTURE_POLL).await;
        }
    });
}
