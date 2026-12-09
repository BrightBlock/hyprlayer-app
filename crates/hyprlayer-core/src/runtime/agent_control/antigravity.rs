//! Antigravity screen classification, numbered-prompt parsing, fallback conversation-id capture,
//! and transcript reply extraction. Complements per-launch hooks and statusLine injection.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use hyprlayer_models::{AgentSignal, AgentTask, PtyAgentState};
use regex::Regex;

use super::pty_agents::{truncate_last_reply, ANTIGRAVITY_ENGINE, LAST_REPLY_BYTES};
use super::pty_controls::NumberedPrompt;
use crate::runtime::terminals::capture_antigravity;
use crate::runtime::HyprlayerRuntime;
use crate::store::now_ms;
use crate::terminal::PtySession;

static AGY_OPTION_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(>)?\s*(\d+)\.\s+(\S.*?)\s*$").expect("a valid antigravity option pattern")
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
}

impl Seen {
    fn idle(self) -> bool {
        matches!(self, Self::Ready | Self::Drafting | Self::Interrupted)
    }
}

/// `None` for a screen that says nothing about the turn: starting up, folder trust, a command menu.
pub(super) fn classify(rows: &[String]) -> Option<Seen> {
    let rows: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .filter(|r| !r.is_empty())
        .collect();
    input_box(&rows).or_else(|| prompt(&rows))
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

fn prompt(rows: &[&str]) -> Option<Seen> {
    let keys = rows
        .iter()
        .rposition(|r| r.contains(MENU_KEYS) && !r.contains(COMPLETION_KEY))?;
    rows[..keys].iter().rev().find_map(|r| {
        let r = r.trim();
        if r == PERMISSION_TITLE {
            Some(Seen::Permission)
        } else {
            r.strip_prefix(QUESTION_PREFIX)
                .and_then(|rest| rest.split_once(": "))
                .filter(|(count, _)| count.contains('/'))
                .map(|_| Seen::Question)
        }
    })
}

/// Why a paste now would not land as a message of its own; `None` when it may go.
pub(super) fn paste_refusal(rows: &[String]) -> Option<&'static str> {
    match classify(rows) {
        Some(Seen::Ready | Seen::Interrupted | Seen::Working) => None,
        Some(Seen::Drafting) => {
            Some("the agent's input holds a person's draft, which a message would send")
        }
        Some(Seen::Permission | Seen::Question) | None => Some("the agent is showing a prompt"),
    }
}

/// The input box is up with nothing over it, so Enter sends what it holds.
pub(super) fn composing(rows: &[String]) -> bool {
    classify(rows).is_some_and(|seen| !matches!(seen, Seen::Permission | Seen::Question))
}

struct AgyOption {
    number: u32,
    label: String,
    highlighted: bool,
}

fn agy_option_row(row: &str) -> Option<AgyOption> {
    let caps = AGY_OPTION_ROW.captures(row)?;
    Some(AgyOption {
        number: caps[2].parse().ok()?,
        label: caps[3].to_string(),
        highlighted: caps.get(1).is_some(),
    })
}

/// Parses an Antigravity numbered permission or question prompt on screen.
pub(super) fn numbered_prompt(rows: &[String]) -> Option<NumberedPrompt> {
    let trimmed: Vec<&str> = rows
        .iter()
        .map(|r| r.trim_end())
        .filter(|r| !r.is_empty())
        .collect();
    if input_box(&trimmed).is_some() || prompt(&trimmed).is_none() {
        return None;
    }
    let keys = rows
        .iter()
        .rposition(|r| r.contains(MENU_KEYS) && !r.contains(COMPLETION_KEY))?;
    let start = rows[..keys]
        .iter()
        .rposition(|r| agy_option_row(r).is_some_and(|o| o.number == 1))?;
    let (options, highlighted) = rows[start..keys]
        .iter()
        .map(|r| r.trim())
        .take_while(|r| !r.is_empty())
        .fold(
            (Vec::<(u32, String)>::new(), None),
            |(mut options, lit), row| match (agy_option_row(row), options.last_mut()) {
                (Some(o), _) => {
                    let lit = lit.or(o.highlighted.then_some(o.number));
                    options.push((o.number, o.label));
                    (options, lit)
                }
                (None, Some((_, label))) => {
                    label.push(' ');
                    label.push_str(row);
                    (options, lit)
                }
                (None, None) => (options, lit),
            },
        );
    if options.is_empty() {
        return None;
    }
    let top = rows[..start]
        .iter()
        .rposition(|r| is_rule(r))
        .map_or(0, |at| at + 1);
    let lines: Vec<&str> = rows[top..start].iter().map(|r| r.trim()).collect();
    let first = lines.iter().position(|l| !l.is_empty())?;
    let last = lines.iter().rposition(|l| !l.is_empty())?;
    Some(NumberedPrompt {
        text: lines[first..=last].join("\n"),
        options,
        highlighted,
    })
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
        chunks.sort_by(|a, b| chunk_sort_key(a).cmp(&chunk_sort_key(b)));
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
            Some("SYSTEM_MESSAGE") => fold_system_task(&v, &mut pending),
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

/// Reads the latest assistant reply after the last user input from an Antigravity `transcript.jsonl`
/// (or a directory of ordered `.jsonl` chunks). Falls back to the matching line in `transcript_full`
/// (joined across chunk files if chunked) when `content` was truncated.
pub fn last_reply_from_transcript(path: &Path) -> Option<String> {
    read_reply_from_transcript(path, true)
}

/// Reads the most recent assistant reply anywhere in an Antigravity transcript, even when a
/// subsequent `USER_INPUT` has not produced a reply yet (used to rebuild `lastReply` on load).
pub fn latest_reply_from_transcript(path: &Path) -> Option<String> {
    read_reply_from_transcript(path, false)
}

fn read_reply_from_transcript(path: &Path, reset_on_user_input: bool) -> Option<String> {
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
        let kind = v.get("type").and_then(serde_json::Value::as_str);
        if reset_on_user_input && kind == Some("USER_INPUT") {
            last = None;
            continue;
        }
        if kind == Some("PLANNER_RESPONSE")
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
    let seen_now = move || {
        let rows = screen.rows()?;
        let seen = classify(&rows)?;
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
                                    (
                                        reply.map(|m| truncate_last_reply(&m, LAST_REPLY_BYTES)),
                                        Some(tasks),
                                    )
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

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from Antigravity CLI 1.5.24 at 100 columns.
    const RULE: &str = "────────────────────────────────────────────────────────────────";
    const MODEL: &str = "                              auto · Gemini 4 Hydrogen · low";

    fn rows(lines: &[&str]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.replace("{rule}", RULE).replace("{model}", MODEL))
            .collect()
    }

    fn ready() -> Vec<String> {
        rows(&[
            " ┃ Gemini 4 Carbon now available!",
            " ┃ esc to dismiss",
            "{rule}",
            "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
            "{rule}",
            "? for shortcuts{model}",
        ])
    }

    fn drafting() -> Vec<String> {
        rows(&[
            "{rule}",
            "> Reply with exactly the word: ok",
            "  second line of the same message",
            "{rule}",
            "{model}",
        ])
    }

    fn working() -> Vec<String> {
        rows(&[
            "────────────────────────────",
            "> Run the shell command: curl -sI https://example.com",
            "⣯  Generating...",
            "{rule}",
            ">",
            "{rule}",
            "esc to cancel{model}",
        ])
    }

    fn permission() -> Vec<String> {
        rows(&[
            "────────────────────────────",
            "> Run the shell command: rm probe.txt",
            "● Ran (rm probe.txt) (ctrl+o to expand)",
            "Command",
            "{rule}",
            "Requesting permission for:",
            "   rm probe.txt",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'rm'",
            "  3. Yes, and always allow for commands that start with 'rm'",
            "  4. No, cancel",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            "esc to cancel{model}",
        ])
    }

    fn question() -> Vec<String> {
        rows(&[
            "? Do you prefer red or blue?",
            "Question",
            "{rule}",
            "Question 1/1: Do you prefer red or blue?",
            "> 1. Red",
            "  2. Blue",
            "  3. Write-in...",
            "  ↑/↓ Navigate · enter Select · esc Skip",
            "esc to cancel{model}",
        ])
    }

    fn interrupted() -> Vec<String> {
        rows(&[
            "> Write a long story",
            "  ⎿  Interrupted · What should Antigravity CLI do instead?",
            "{rule}",
            ">",
            "{rule}",
            "? for shortcuts{model}",
        ])
    }

    fn background_task() -> Vec<String> {
        rows(&[
            "> Run exactly this shell command: rm -i outside.txt",
            "  The command is waiting for interactive confirmation.",
            "{rule}",
            ">",
            "{rule}",
            "  ● [12:12:43] rm -i outside.txt running",
            "{rule}",
            "? for shortcuts{model} · 1 task(s) · /tasks",
        ])
    }

    fn command_menu() -> Vec<String> {
        rows(&[
            "{rule}",
            "> /mo",
            "{rule}",
            "> /model                   Set a model",
            "  /permissions             Manage tool permissions",
            "  ↑/↓ Navigate · enter Select · tab Complete",
            "esc to cancel{model}",
        ])
    }

    fn folder_trust() -> Vec<String> {
        rows(&[
            "Accessing workspace:",
            "/path/to/ws",
            "Do you trust the contents of this project?",
            "> Yes, I trust this folder",
            "  No, exit",
            "  ↑/↓ Navigate · enter Confirm",
            "{model}",
        ])
    }

    #[test]
    fn an_empty_input_box_reads_as_ready_and_takes_a_paste() {
        assert_eq!(classify(&ready()), Some(Seen::Ready));
        assert_eq!(paste_refusal(&ready()), None);
    }

    #[test]
    fn the_auto_mode_startup_banner_is_not_a_prompt() {
        let with_banner = rows(&[
            " ┃ Auto is now the default agent mode",
            " ┃ Press Shift+Tab to switch agent modes, or change Agent Mode in /config.",
            " ┃ esc to dismiss",
            "{rule}",
            "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
            "{rule}",
            "? for shortcuts{model}",
        ]);
        assert_eq!(classify(&with_banner), Some(Seen::Ready));
        assert_eq!(paste_refusal(&with_banner), None);
        assert!(composing(&with_banner));
        assert!(!super::super::pty_controls::covered(&with_banner));
    }

    #[test]
    fn a_draft_pasted_before_the_model_footer_loads_still_allows_enter() {
        // Captured from agy 1.5.27: `? for shortcuts` clears on paste before the model name arrives.
        let pasted_early = rows(&[
            " ▄▀▀▄        Antigravity CLI 1.5.27",
            "{rule}",
            "> [from agent \"Lead Engineer\" · test]",
            "  Read /tmp/brief.md and do it.",
            "{rule}",
        ]);
        assert_eq!(classify(&pasted_early), Some(Seen::Drafting));
        assert!(paste_refusal(&pasted_early).unwrap().contains("draft"));
        assert!(composing(&pasted_early));

        // An empty box with no footer yet is still mid-startup, not ready or composing.
        let bare_box = rows(&["{rule}", ">", "{rule}"]);
        assert_eq!(classify(&bare_box), None);
        assert!(!composing(&bare_box));
    }

    #[test]
    fn a_draft_reads_as_idle_and_refuses_a_paste_but_not_its_enter() {
        assert_eq!(classify(&drafting()), Some(Seen::Drafting));
        assert!(paste_refusal(&drafting()).unwrap().contains("draft"));
        assert!(composing(&drafting()));
    }

    #[test]
    fn a_running_turn_reads_as_working() {
        assert_eq!(classify(&working()), Some(Seen::Working));
    }

    #[test]
    fn a_background_task_under_the_box_leaves_the_turn_ready() {
        assert_eq!(classify(&background_task()), Some(Seen::Ready));
        assert_eq!(paste_refusal(&background_task()), None);
    }

    #[test]
    fn a_permission_menu_refuses_a_paste_and_its_enter() {
        assert_eq!(classify(&permission()), Some(Seen::Permission));
        assert!(paste_refusal(&permission()).is_some());
        assert!(!composing(&permission()));
    }

    #[test]
    fn a_question_menu_refuses_a_paste_and_its_enter() {
        assert_eq!(classify(&question()), Some(Seen::Question));
        assert!(paste_refusal(&question()).is_some());
        assert!(!composing(&question()));
    }

    #[test]
    fn an_interrupted_turn_reads_as_interrupted_until_the_next_one() {
        assert_eq!(classify(&interrupted()), Some(Seen::Interrupted));
        let mut later = interrupted();
        later.insert(2, "  a later answer".into());
        assert_eq!(classify(&later), Some(Seen::Ready));
    }

    #[test]
    fn folder_trust_and_command_menus_say_nothing_and_take_no_paste() {
        for screen in [folder_trust(), command_menu(), rows(&[])] {
            assert_eq!(classify(&screen), None, "{screen:?}");
            assert!(paste_refusal(&screen).is_some());
        }
        assert!(super::super::pty_controls::folder_trust(&folder_trust()).is_some());
    }

    #[test]
    fn what_shows_next_becomes_the_events_that_get_the_agent_there() {
        let names = |last, now| -> Vec<&str> { events(last, now).iter().map(|e| e.0).collect() };
        assert_eq!(names(None, Seen::Ready), ["SessionStart"]);
        assert_eq!(names(Some(Seen::Ready), Seen::Drafting), [""; 0]);
        assert_eq!(
            names(Some(Seen::Drafting), Seen::Working),
            ["UserPromptSubmit"]
        );
        assert_eq!(names(Some(Seen::Working), Seen::Working), [""; 0]);
        assert_eq!(
            names(Some(Seen::Working), Seen::Permission),
            ["PermissionRequest"]
        );
        assert_eq!(
            names(Some(Seen::Permission), Seen::Working),
            ["UserPromptSubmit"]
        );
        assert_eq!(names(Some(Seen::Working), Seen::Question), ["PreToolUse"]);
        assert_eq!(names(Some(Seen::Working), Seen::Ready), ["Stop"]);
        assert_eq!(names(Some(Seen::Working), Seen::Interrupted), ["Interrupt"]);
        assert_eq!(names(Some(Seen::Interrupted), Seen::Ready), [""; 0]);
    }

    #[test]
    fn numbered_prompt_parses_permission_and_question_menus_only() {
        let perm = numbered_prompt(&permission()).expect("permission prompt parsed");
        assert_eq!(
            perm.text,
            "Requesting permission for:\nrm probe.txt\nRun this command?"
        );
        assert_eq!(
            perm.options,
            vec![
                (1, "Yes, run command".to_string()),
                (
                    2,
                    "Yes, and always allow in this conversation for commands that start with 'rm'"
                        .to_string()
                ),
                (
                    3,
                    "Yes, and always allow for commands that start with 'rm'".to_string()
                ),
                (4, "No, cancel".to_string()),
            ]
        );
        assert_eq!(perm.highlighted, Some(1));
        assert_eq!(permission_tool(&perm.text), Some("Bash"));

        let q = numbered_prompt(&question()).expect("question prompt parsed");
        assert_eq!(q.text, "Question 1/1: Do you prefer red or blue?");
        assert_eq!(
            q.options,
            vec![
                (1, "Red".to_string()),
                (2, "Blue".to_string()),
                (3, "Write-in...".to_string()),
            ]
        );
        assert_eq!(q.highlighted, Some(1));

        for non_prompt in [
            ready(),
            drafting(),
            working(),
            command_menu(),
            folder_trust(),
        ] {
            assert_eq!(numbered_prompt(&non_prompt), None, "{non_prompt:?}");
        }
    }

    #[test]
    fn last_reply_from_transcript_reads_latest_turn_and_untruncates() {
        let dir = tempfile::tempdir().unwrap();
        let compact = dir.path().join("transcript.jsonl");
        let full = dir.path().join("transcript_full.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"first"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"old reply"}"#,
            r#"{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"second"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file"}]}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","content":"short...","truncated_fields":["content"]}"#,
        ];
        std::fs::write(&compact, lines.join("\n") + "\n").unwrap();
        let full_lines = [
            lines[0],
            lines[1],
            lines[2],
            lines[3],
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","content":"complete untruncated answer"}"#,
        ];
        std::fs::write(&full, full_lines.join("\n") + "\n").unwrap();

        assert_eq!(
            last_reply_from_transcript(&compact).as_deref(),
            Some("complete untruncated answer")
        );
    }

    #[test]
    fn last_reply_joins_transcript_full_chunks_even_when_a_line_splits_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let compact = dir.path().join("transcript.jsonl");
        let compact_lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"write essay"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"start...","truncated_fields":["content"]}"#,
        ];
        std::fs::write(&compact, compact_lines.join("\n") + "\n").unwrap();

        let full_text = format!("Opening — {} — Closing", "paragraph café ".repeat(40));
        let full_line = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "content": full_text,
        })
        .to_string();
        let raw_full = format!("{}\n{full_line}\n", compact_lines[0]);
        let bytes = raw_full.as_bytes();

        // Split right inside the second line — including mid-UTF-8 codepoint — across three chunks.
        let split1 = compact_lines[0].len() + 45;
        let split2 = bytes.iter().rposition(|&b| b == 0xc3).unwrap() + 1;
        assert!(split2 > split1 && split2 < bytes.len());
        let chunks_dir = dir.path().join("chunks").join("transcript_full");
        std::fs::create_dir_all(&chunks_dir).unwrap();
        std::fs::write(chunks_dir.join("00000000.jsonl"), &bytes[..split1]).unwrap();
        std::fs::write(chunks_dir.join("00000001.jsonl"), &bytes[split1..split2]).unwrap();
        std::fs::write(chunks_dir.join("00000002.jsonl"), &bytes[split2..]).unwrap();

        // Compact transcript falls back to the ordered chunks and reconstructs the split line.
        assert_eq!(
            last_reply_from_transcript(&compact).as_deref(),
            Some(full_text.as_str())
        );
        // Passing the chunk directory directly also works.
        assert_eq!(
            last_reply_from_transcript(&chunks_dir).as_deref(),
            Some(full_text.as_str())
        );
    }

    #[test]
    fn transcript_stop_state_and_screen_track_pending_background_tasks() {
        assert_eq!(
            screen_pending_tasks(&background_task()),
            vec![AgentTask {
                id: "screen:rm -i outside.txt".into(),
                label: "rm -i outside.txt".into(),
            }]
        );
        assert!(screen_pending_tasks(&ready()).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let compact = dir.path().join("transcript.jsonl");
        let lines = [
            serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "content": "run checks"
            }),
            // A DONE tool output quoting the background phrase must NOT count as a running task.
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": "Tool is running as a background task with task id: fake/task-0\nTask Description: quoted"
            }),
            serde_json::json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "content": "Created At: now\nTool is running as a background task with task id: c1/task-2\nTask Description: cargo test\n"
            }),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "content": "Created At: now\nTool is running as a background task with task id: c1/task-3\nTask Description: pnpm lint\n"
            }),
            serde_json::json!({
                "step_index": 4,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "content": "Created At: now\nTool is running as a background task with task id: c1/task-4\nTask Description: sleep 60\n"
            }),
            // Progress notice leaves task-2 pending.
            serde_json::json!({
                "step_index": 5,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": "[Message] sender=c1/task-2 content=Background command is still running after 120s: cargo test"
            }),
            // task-3 finished via SYSTEM_MESSAGE.
            serde_json::json!({
                "step_index": 6,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": "[Message] sender=c1/task-3 content=Task id \"c1/task-3\" finished with result:\nexit 0"
            }),
            // task-4 cancelled via manage_task.
            serde_json::json!({
                "step_index": 7,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": "Created At: now\nCompleted At: now\nTask \"c1/task-4\" cancelled."
            }),
            serde_json::json!({
                "step_index": 8,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "Waiting on cargo test."
            }),
        ];
        std::fs::write(
            &compact,
            lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let (reply, pending) = transcript_stop_state(&compact).unwrap();
        assert_eq!(reply.as_deref(), Some("Waiting on cargo test."));
        assert_eq!(
            pending,
            vec![AgentTask {
                id: "c1/task-2".into(),
                label: "cargo test".into(),
            }]
        );

        // Server-restart notice clears all prior pending tasks.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&compact)
            .unwrap();
        let notice = serde_json::json!({
            "step_index": 9,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "content": "[Message] sender=system content=[Notice] All your subagents and background tasks have been stopped due to server restart."
        });
        std::io::Write::write_all(&mut file, format!("{notice}\n").as_bytes()).unwrap();
        let (_, after_notice) = transcript_stop_state(&compact).unwrap();
        assert!(after_notice.is_empty());
    }

    #[test]
    fn permission_tool_identifies_known_prompts_and_fails_closed_on_unknown() {
        assert_eq!(
            permission_tool("Requesting permission for:\nrm probe.txt\nRun this command?"),
            Some("Bash")
        );
        assert_eq!(
            permission_tool("Requesting permission for:\nsrc/main.rs\nAccept this file edit?"),
            Some("Edit")
        );
        assert_eq!(
            permission_tool("Requesting permission for:\nsrc/new.rs\nAllow creation of this file?"),
            Some("Write")
        );
        assert_eq!(
            permission_tool(
                "Requesting permission for:\nhttps://example.com\nAllow access to this URL?"
            ),
            Some("WebFetch")
        );
        // Generic file access or arbitrary tool calls fail closed (`None`).
        assert_eq!(
            permission_tool("Requesting permission for:\n/etc/hosts\nAllow access to this file?"),
            None
        );
        assert_eq!(
            permission_tool("Requesting permission for:\nmcp/tool\nAllow calling this tool?"),
            None
        );
        // A command preview containing another question string cannot spoof the final question line.
        assert_eq!(
            permission_tool(
                "Requesting permission for:\necho 'Accept this file edit?'\nRun this command?"
            ),
            Some("Bash")
        );
    }
}

#[cfg(all(test, unix))]
mod integration {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use hyprlayer_models::{
        AgentCaller, AgentControlLevel, Harness, MessageDelivery, PermissionMode, PromptAnswer,
        PtyAgentState, ScreenAsk, SpawnPtyAgentRequest, WaitUntil, WakeCondition,
    };

    use super::super::{resume, AgentControlEndpoint, AgentIdentity};
    use crate::pipeline::Stage;
    use crate::runtime::{HyprlayerRuntime, RuntimeEnvironment, RuntimeOptions, RuntimePaths};
    use crate::store::{NewSession, NewWorkstream, WorktreeMode};

    const CONV_ID: &str = "agy-conv-e2e-1";

    /// A fake `agy` TUI that reproduces agy 1.5.27's startup banner, empty post-paste footer,
    /// bracketed paste + Enter, permission prompt navigation, Esc interrupt, and brain transcript.
    const FAKE_AGY: &str = r#"#!/usr/bin/env python3
import json, os, select, sqlite3, sys, termios, time, tty

argv = sys.argv[1:]
log_dir = __LOG_DIR__
home_dir = __HOME_DIR__
conv_id = __CONV_ID__ or f"agy-conv-pid-{os.getpid()}"
for i, a in enumerate(argv):
    if a == "--conversation" and i + 1 < len(argv):
        conv_id = argv[i + 1]

os.makedirs(log_dir, exist_ok=True)
with open(os.path.join(log_dir, "launches.jsonl"), "a") as f:
    f.write(json.dumps({
        "argv": argv,
        "env": {k: v for k, v in os.environ.items() if k.startswith("HYPRLAYER_")},
    }) + "\n")

RULE = "─" * 64
MODEL = "                              auto · Gemini 4 Neon · high"

def write(s):
    os.write(1, s.encode("utf-8"))

def paint(lines):
    write("\x1b[2J\x1b[H" + "\r\n".join(lines))

def paint_startup():
    # Exact agy 1.5.27 startup: Auto banner + empty box + `? for shortcuts` with NO model yet.
    paint([
        " ┃ Auto is now the default agent mode",
        " ┃ Press Shift+Tab to switch agent modes, or change Agent Mode in /config.",
        " ┃ esc to dismiss",
        RULE,
        "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
        RULE,
        "? for shortcuts",
    ])

def paint_draft_no_footer(text):
    # Reproduces agy 1.5.27 clearing `? for shortcuts` on paste before the model footer loads.
    lines = text.splitlines() or [""]
    box = [f"> {lines[0]}"] + [f"  {l}" for l in lines[1:]]
    paint([
        " ┃ Auto is now the default agent mode",
        " ┃ esc to dismiss",
        RULE,
        *box,
        RULE,
    ])

def paint_working():
    paint([
        "⣯  Generating...",
        RULE,
        ">",
        RULE,
        f"esc to cancel{MODEL}",
    ])

def paint_ready(interrupted=False, bg_task=None):
    top = ["  ⎿  Interrupted · What should Antigravity CLI do instead?"] if interrupted else []
    if bg_task:
        paint([
            *top,
            RULE,
            ">",
            RULE,
            f"  ● [12:12:43] {bg_task} running",
            RULE,
            f"? for shortcuts{MODEL} · 1 task(s) · /tasks",
        ])
    else:
        paint([
            *top,
            RULE,
            ">",
            RULE,
            f"? for shortcuts{MODEL}",
        ])

def paint_perm(idx, unknown=False):
    if unknown:
        opts = [(1, "Yes, allow tool call"), (2, "No, cancel")]
        header = [
            "Tool",
            RULE,
            "Requesting permission for:",
            "   mcp/custom_tool",
            "Allow calling this tool?",
        ]
    else:
        opts = [
            (1, "Yes, run command"),
            (2, "Yes, and always allow in this conversation for commands that start with 'rm'"),
            (3, "Yes, and always allow for commands that start with 'rm'"),
            (4, "No, cancel"),
        ]
        header = [
            "Command",
            RULE,
            "Requesting permission for:",
            "   rm probe.txt",
            "Run this command?",
        ]
    opt_lines = []
    for i, (num, label) in enumerate(opts):
        prefix = "> " if i == idx else "  "
        opt_lines.append(f"{prefix}{num}. {label}")
    paint([
        *header,
        *opt_lines,
        "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
        f"esc to cancel{MODEL}",
    ])

def register_conversation():
    db_path = os.path.join(home_dir, ".gemini", "antigravity-cli", "conversation_summaries.db")
    os.makedirs(os.path.dirname(db_path), exist_ok=True)
    conn = sqlite3.connect(db_path, timeout=10.0)
    try:
        conn.execute(
            "CREATE TABLE IF NOT EXISTS conversation_summaries ("
            "conversation_id TEXT PRIMARY KEY, "
            "workspace_uris TEXT NOT NULL, "
            "last_modified_time TEXT NOT NULL)"
        )
        uri = "file://" + os.getcwd()
        conn.execute(
            "INSERT OR REPLACE INTO conversation_summaries "
            "(conversation_id, workspace_uris, last_modified_time) VALUES (?, ?, ?)",
            (conv_id, json.dumps([uri]), "2026-04-16T00:00:00Z"),
        )
        conn.commit()
    finally:
        conn.close()

def append_transcript(entry):
    register_conversation()
    tdir = os.path.join(home_dir, ".gemini", "antigravity-cli", "brain", conv_id, ".system_generated", "logs")
    os.makedirs(tdir, exist_ok=True)
    with open(os.path.join(tdir, "transcript.jsonl"), "a") as f:
        f.write(json.dumps(entry) + "\n")

def log_line(name, text):
    with open(os.path.join(log_dir, name), "a") as f:
        f.write(text + "\n")

fd = 0
old = termios.tcgetattr(fd)
tty.setraw(fd)
try:
    paint_startup()
    buf = b""
    draft = ""
    in_paste = False
    state = "ready"
    perm_idx = 0
    perm_unknown = False
    perm_nums = [1, 2, 3, 4]
    finish_file = os.path.join(log_dir, "finish")

    while True:
        if state == "busy" and os.path.exists(finish_file):
            try:
                os.remove(finish_file)
            except OSError:
                pass
            append_transcript({
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "turn finished",
            })
            state = "ready"
            paint_ready()

        r, _, _ = select.select([fd], [], [], 0.05)
        if not r:
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        buf += chunk

        while buf:
            if in_paste:
                end = buf.find(b"\x1b[201~")
                if end == -1:
                    break
                draft += buf[:end].decode("utf-8", errors="replace")
                buf = buf[end + 6:]
                in_paste = False
                if state == "ready":
                    paint_draft_no_footer(draft)
                continue

            if buf.startswith(b"\x1b[200~"):
                buf = buf[6:]
                in_paste = True
                continue

            if buf.startswith(b"\x1b[A"):
                buf = buf[3:]
                if state == "perm" and perm_idx > 0:
                    perm_idx -= 1
                    paint_perm(perm_idx, perm_unknown)
                continue

            if buf.startswith(b"\x1b[B"):
                buf = buf[3:]
                if state == "perm" and perm_idx + 1 < len(perm_nums):
                    perm_idx += 1
                    paint_perm(perm_idx, perm_unknown)
                continue

            # Could be an incomplete escape sequence; wait briefly if just `\x1b[`.
            if buf == b"\x1b[":
                break

            b0 = buf[0:1]
            buf = buf[1:]

            if b0 == b"\x1b":
                if state in ("busy", "perm"):
                    log_line("events.log", "INTERRUPTED")
                    state = "ready"
                    paint_ready(interrupted=True)
                continue

            if b0 in (b"\r", b"\n"):
                if state == "perm":
                    chosen = perm_nums[perm_idx]
                    log_line("answers.log", str(chosen))
                    append_transcript({
                        "source": "MODEL",
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "content": f"approved option {chosen}",
                    })
                    state = "ready"
                    paint_ready()
                    continue

                if state == "ready" and draft.strip():
                    prompt = draft
                    draft = ""
                    log_line("submitted.jsonl", json.dumps(prompt))
                    append_transcript({
                        "source": "USER_EXPLICIT",
                        "type": "USER_INPUT",
                        "status": "DONE",
                        "content": prompt,
                    })
                    paint_working()
                    if "EXIT_NOW" in prompt:
                        sys.exit(0)
                    elif "ASK_UNKNOWN_PERM" in prompt:
                        state = "perm"
                        perm_idx = 0
                        perm_unknown = True
                        perm_nums = [1, 2]
                        time.sleep(0.15)
                        paint_perm(perm_idx, True)
                    elif "ASK_PERM" in prompt:
                        state = "perm"
                        perm_idx = 0
                        perm_unknown = False
                        perm_nums = [1, 2, 3, 4]
                        time.sleep(0.15)
                        paint_perm(perm_idx, False)
                    elif "STAY_BUSY" in prompt:
                        state = "busy"
                    elif "BG_TASK" in prompt:
                        time.sleep(0.15)
                        append_transcript({
                            "source": "MODEL",
                            "type": "GENERIC",
                            "status": "RUNNING",
                            "content": f"Created At: now\nTool is running as a background task with task id: {conv_id}/task-9\nTask Description: cargo test -j 4\n",
                        })
                        append_transcript({
                            "source": "MODEL",
                            "type": "PLANNER_RESPONSE",
                            "status": "DONE",
                            "content": "Waiting on cargo test -j 4 in the background.",
                        })
                        state = "ready"
                        paint_ready(bg_task="cargo test -j 4")
                    else:
                        time.sleep(0.15)
                        first_line = prompt.splitlines()[0]
                        append_transcript({
                            "source": "MODEL",
                            "type": "PLANNER_RESPONSE",
                            "status": "DONE",
                            "content": f"reply to: {first_line}",
                        })
                        state = "ready"
                        paint_ready()
                continue
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;

    async fn open_runtime(root: &Path, with_endpoint: bool) -> Arc<HyprlayerRuntime> {
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut process_env = BTreeMap::new();
        if let Some(path) = std::env::var_os("PATH") {
            process_env.insert(OsString::from("PATH"), path);
        }

        let plugin_dir = root.join("plugin");
        std::fs::create_dir_all(plugin_dir.join("skills/orchestrate")).unwrap();
        std::fs::write(
            plugin_dir.join("skills/orchestrate/SKILL.md"),
            "---\nname: orchestrate\ndescription: Coordinate hyprlayer agents.\n---\n",
        )
        .unwrap();

        let endpoint = with_endpoint.then(|| AgentControlEndpoint {
            ctl: root.join("fake-ctl"),
            socket: root.join("hyprlayer.sock"),
            plugin_dir: Some(plugin_dir),
            runtime_dir: None,
        });

        let environment = RuntimeEnvironment {
            home_dir: home.clone(),
            process_cwd: home,
            process_env,
            env_overlay: Default::default(),
        };
        let paths = RuntimePaths {
            hyprlayer_config_file: root.join("hyprlayer-config.json"),
            app_config_dir: root.join("app-config"),
            app_data_dir: root.join("app-data"),
            default_worktree_root: root.join("worktrees"),
            default_repos_root: root.join("repos"),
            opencode_config_file: root.join("opencode.json"),
            opencode_auth_file: root.join("opencode-auth.json"),
            opencode_data_dir: root.join("opencode-data"),
            claude_config_dir: root.join("claude"),
            claude_managed_settings_files: Vec::new(),
            codex_home: root.join("codex"),
            agent_roots: Vec::new(),
            download_dir: root.join("downloads"),
        };
        let options = RuntimeOptions {
            environment,
            paths,
            agent_control: endpoint,
        };
        let rt = HyprlayerRuntime::open(options).await.unwrap();
        rt.settings
            .update(|s| s.agent_control.level = AgentControlLevel::Full)
            .await
            .unwrap();
        rt
    }

    fn install_fake_agy(root: &Path, log_dir: &Path) -> String {
        install_fake_agy_with_id(root, log_dir, Some(CONV_ID))
    }

    fn install_fake_agy_with_id(root: &Path, log_dir: &Path, conv_id: Option<&str>) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("fake-agy");
        let home = root.join("home");
        let conv_literal = match conv_id {
            Some(id) => serde_json::to_string(id).unwrap(),
            None => "None".to_string(),
        };
        let body = FAKE_AGY
            .replace(
                "__LOG_DIR__",
                &serde_json::to_string(&log_dir.display().to_string()).unwrap(),
            )
            .replace(
                "__HOME_DIR__",
                &serde_json::to_string(&home.display().to_string()).unwrap(),
            )
            .replace("__CONV_ID__", &conv_literal);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    async fn setup_engine_and_workstreams(
        rt: &HyprlayerRuntime,
        root: &Path,
        fake_agy: &str,
    ) -> (String, String, AgentIdentity) {
        rt.settings
            .update(|s| {
                let engine = s
                    .multiplexer
                    .engines
                    .iter_mut()
                    .find(|e| e.id == "antigravity")
                    .unwrap();
                engine.command = fake_agy.to_string();
                engine.args = Vec::new();
            })
            .await
            .unwrap();

        let project = root.join("repo");
        let worktree = root.join("wt-child");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let main = rt
            .db
            .insert_workstream(NewWorkstream {
                project_path: project.display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: project.display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Inplace,
            })
            .unwrap()
            .id;
        let child = rt
            .db
            .insert_workstream(NewWorkstream {
                project_path: project.display().to_string(),
                title: "child".into(),
                slug: "child".into(),
                branch: "feat/child".into(),
                worktree_path: worktree.display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Isolated,
            })
            .unwrap()
            .id;

        rt.db
            .insert_session(NewSession {
                id: "lead".into(),
                workstream_id: main.clone(),
                stage: Stage::General,
                harness: Harness::Claude,
                cwd: project.display().to_string(),
                first_input: None,
            })
            .unwrap();
        rt.db.mark_session_lead("lead").unwrap();
        rt.db.settle_session("lead").unwrap();

        let lead = AgentIdentity {
            caller: AgentCaller::Session {
                session_id: "lead".into(),
            },
            workstream_id: main.clone(),
            project_path: project.display().to_string(),
            depth: 0,
            parent: None,
            launch_mode: Some(PermissionMode::Auto),
            report_only: false,
            harness: Some(Harness::Claude),
            lead: true,
        };
        (main, child, lead)
    }

    async fn eventually(timeout: Duration, check: impl Fn() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while !check() {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }

    fn read_jsonl(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .map(|s| {
                s.lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn antigravity_end_to_end_spawn_banner_capture_prompts_messaging_wake_and_mcp() {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        let fake_agy = install_fake_agy(root.path(), &log_dir);
        let rt = open_runtime(root.path(), true).await;
        let (_main, child_ws, lead) =
            setup_engine_and_workstreams(&rt, root.path(), &fake_agy).await;

        // 1. Spawn as a NON-bypass caller with Auto mode + effort + model + prompt.
        let agent = rt
            .agent_control()
            .spawn_pty_agent(
                &lead,
                SpawnPtyAgentRequest {
                    workstream_id: child_ws.clone(),
                    engine_id: "antigravity".into(),
                    stage: None,
                    attached_docs: Vec::new(),
                    prompt: Some("ASK_PERM run the probe".into()),
                    bypass: false,
                    permission_mode: Some(PermissionMode::Auto),
                    model: Some("gemini-4-neon".into()),
                    effort: Some("high".into()),
                    title: Some("Agy worker".into()),
                },
            )
            .await
            .expect("non-bypass caller can spawn antigravity");
        let tid = agent.terminal_id.clone();

        // Criterion 5: verify injected --settings, --add-dir, hooks.json, mcp_config.json, skill,
        // and that the minted token inside mcp_config.json identifies this agent and its spawner.
        assert!(
            eventually(Duration::from_secs(10), || {
                !read_jsonl(&log_dir.join("launches.jsonl")).is_empty()
            })
            .await,
            "fake agy launched"
        );
        let launch = read_jsonl(&log_dir.join("launches.jsonl")).remove(0);
        let argv: Vec<String> = launch["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(argv.windows(2).any(|w| w == ["--mode", "auto"]), "{argv:?}");
        assert!(
            argv.windows(2).any(|w| w == ["--effort", "high"]),
            "{argv:?}"
        );
        assert!(
            argv.windows(2).any(|w| w == ["--model", "gemini-4-neon"]),
            "{argv:?}"
        );
        let add_dir = argv
            .windows(2)
            .find_map(|w| (w[0] == "--add-dir").then(|| PathBuf::from(&w[1])))
            .expect("--add-dir injected");
        assert!(add_dir.join(".agents/hooks.json").is_file());
        assert!(add_dir
            .join(".agents/plugins/hyprlayer/skills/orchestrate/SKILL.md")
            .is_file());
        let mcp_json: serde_json::Value = serde_json::from_slice(
            &std::fs::read(add_dir.join(".agents/mcp_config.json")).unwrap(),
        )
        .unwrap();
        let token = mcp_json["mcpServers"]["hyprlayer"]["env"]["HYPRLAYER_AGENT_TOKEN"]
            .as_str()
            .expect("minted token in mcp_config.json");
        let agy_identity = rt
            .agent_control()
            .identify(token)
            .expect("MCP token resolves to the live agy terminal");
        assert_eq!(
            agy_identity.caller,
            AgentCaller::Terminal {
                terminal_id: tid.clone()
            }
        );
        assert_eq!(agy_identity.parent, Some(lead.caller.clone()));
        let whoami = rt.agent_control().whoami(&agy_identity).await;
        assert_eq!(whoami.level, AgentControlLevel::Full);
        assert_eq!(whoami.permission_mode, Some(PermissionMode::Auto));
        // Calling send_message back to the Lead spawner passes require_full, workstream scope,
        // rank check, and spawner hop exemption (stopping only because the test Lead has no live harness).
        let msg_err = rt
            .agent_control()
            .send_message(&agy_identity, "lead", "mid-task report from agy", false)
            .await
            .unwrap_err();
        assert!(
            msg_err.to_string().contains("never started a conversation"),
            "unexpected refusal messaging spawner: {msg_err}"
        );

        // Status reports from `statusline antigravity` populate model, effort, context and mode.
        rt.agent_control().report_status(
            token,
            hyprlayer_models::AgentStatusReport {
                model: Some("Gemini 4 Neon (High)".into()),
                effort: Some("high".into()),
                context: Some(hyprlayer_models::PtyAgentContext {
                    tokens: 12_000,
                    window: 1_048_576,
                    percent: Some(1),
                }),
                session_id: None,
                permission_mode: Some("acceptEdits".into()),
            },
        );
        let snap = rt.pty_agents.snapshot(&tid).unwrap();
        assert_eq!(
            snap.agent.status.model.as_deref(),
            Some("Gemini 4 Neon (High)")
        );
        assert_eq!(snap.agent.status.effort.as_deref(), Some("high"));
        assert_eq!(
            snap.agent.status.permission_mode.as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            snap.agent.status.context.as_ref().map(|c| c.tokens),
            Some(12_000)
        );

        // Criterion 1: first prompt submitted automatically past Auto banner + empty footer.
        let waited = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::NeedsYou, 15_000)
            .await
            .unwrap();
        assert_eq!(waited.state, "needs_you", "{waited:?}");

        // Criterion 2: list_pty_agents reports non-null providerSessionId once conversation starts.
        assert!(
            eventually(Duration::from_secs(10), || {
                rt.terminals()
                    .list_pty_agents(Some(&child_ws))
                    .into_iter()
                    .any(|a| {
                        a.terminal_id == tid && a.provider_session_id.as_deref() == Some(CONV_ID)
                    })
            })
            .await,
            "provider_session_id captured"
        );

        // Criterion 4a: read_prompt + standing-grant refusal + single-call approval + lastReply.
        let prompt = rt
            .agent_control()
            .read_pty_prompt(&lead, &tid)
            .await
            .expect("read_pty_prompt parses agy permission prompt");
        assert_eq!(prompt.kind, ScreenAsk::Permission);
        assert_eq!(prompt.options.len(), 4, "{prompt:?}");
        for standing_option in [2, 3] {
            assert!(
                rt.agent_control()
                    .answer_prompt(
                        &lead,
                        PromptAnswer::Screen {
                            terminal_id: tid.clone(),
                            prompt_id: prompt.prompt_id.clone(),
                            option: standing_option,
                        },
                    )
                    .await
                    .is_err(),
                "standing grant option {standing_option} must be refused"
            );
        }
        rt.agent_control()
            .answer_prompt(
                &lead,
                PromptAnswer::Screen {
                    terminal_id: tid.clone(),
                    prompt_id: prompt.prompt_id.clone(),
                    option: 1,
                },
            )
            .await
            .expect("single-call approval option 1 succeeds");
        let idle = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::Idle, 15_000)
            .await
            .unwrap();
        assert_eq!(idle.state, "idle", "{idle:?}");
        assert_eq!(idle.last_reply.as_deref(), Some("approved option 1"));

        // Criterion 4b: message_agent queue while working, then deliver on idle.
        let sent = rt
            .agent_control()
            .send_pty_message(&lead, &tid, "STAY_BUSY first", false)
            .await
            .unwrap();
        assert_eq!(sent, MessageDelivery::Sent);
        assert!(
            eventually(Duration::from_secs(10), || {
                rt.pty_agents
                    .snapshot(&tid)
                    .is_some_and(|s| s.agent.state == PtyAgentState::Working)
            })
            .await,
            "entered Working"
        );
        let queued = rt
            .agent_control()
            .send_pty_message(&lead, &tid, "QUEUED_FOLLOWUP", false)
            .await
            .unwrap();
        assert_eq!(queued, MessageDelivery::Queued);
        std::fs::write(log_dir.join("finish"), "").unwrap();
        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("submitted.jsonl"))
                    .iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains("QUEUED_FOLLOWUP")))
            })
            .await,
            "queued message delivered after turn ended"
        );
        let idle = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::Idle, 15_000)
            .await
            .unwrap();
        assert_eq!(idle.state, "idle");

        // Criterion 4c: message_agent with interrupt=true sends Esc, then delivers new prompt.
        rt.agent_control()
            .send_pty_message(&lead, &tid, "STAY_BUSY second", false)
            .await
            .unwrap();
        assert!(
            eventually(Duration::from_secs(10), || {
                rt.pty_agents
                    .snapshot(&tid)
                    .is_some_and(|s| s.agent.state == PtyAgentState::Working)
            })
            .await,
        );
        let interrupted = rt
            .agent_control()
            .send_pty_message(&lead, &tid, "AFTER_INTERRUPT", true)
            .await
            .unwrap();
        assert_eq!(interrupted, MessageDelivery::Interrupted);
        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("submitted.jsonl"))
                    .iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains("AFTER_INTERRUPT")))
            })
            .await,
            "post-interrupt message delivered"
        );
        assert!(std::fs::read_to_string(log_dir.join("events.log"))
            .unwrap_or_default()
            .contains("INTERRUPTED"));
        let idle = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::Idle, 15_000)
            .await
            .unwrap();
        assert_eq!(idle.state, "idle");

        // Criterion 4d: stop_agent (`interrupt_pty_agent`) sends Esc and returns to Idle.
        rt.agent_control()
            .send_pty_message(&lead, &tid, "STAY_BUSY third", false)
            .await
            .unwrap();
        assert!(
            eventually(Duration::from_secs(10), || {
                rt.pty_agents
                    .snapshot(&tid)
                    .is_some_and(|s| s.agent.state == PtyAgentState::Working)
            })
            .await,
        );
        rt.agent_control()
            .interrupt_pty_agent(&lead, &tid)
            .await
            .unwrap();
        let idle = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::Idle, 15_000)
            .await
            .unwrap();
        assert_eq!(idle.state, "idle");

        // Criterion 4e: wake_when on Terminal Exited fires when the agent exits.
        let wake = rt
            .agent_control()
            .wake_when(
                &lead,
                WakeCondition::Terminal {
                    terminal_id: tid.clone(),
                    until: WaitUntil::Exited,
                },
                Some(30_000),
            )
            .await
            .unwrap();
        assert_eq!(rt.agent_control().list_wakes(&lead).len(), 1);
        rt.agent_control()
            .send_pty_message(&lead, &tid, "EXIT_NOW", false)
            .await
            .unwrap();
        let exited = rt
            .agent_control()
            .wait_pty_agent(&lead, &tid, WaitUntil::Exited, 15_000)
            .await
            .unwrap();
        assert_eq!(exited.state, "exited");
        assert!(
            eventually(Duration::from_secs(10), || {
                rt.agent_control()
                    .list_wakes(&lead)
                    .iter()
                    .all(|w| w.id != wake.id)
            })
            .await,
            "wake_when(Exited) fired and cleared"
        );

        rt.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn antigravity_server_restart_relaunches_working_agent_with_conversation_id_and_nudge() {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        let fake_agy = install_fake_agy(root.path(), &log_dir);

        let rt1 = open_runtime(root.path(), true).await;
        let (_main, child_ws, lead) =
            setup_engine_and_workstreams(&rt1, root.path(), &fake_agy).await;

        let agent = rt1
            .agent_control()
            .spawn_pty_agent(
                &lead,
                SpawnPtyAgentRequest {
                    workstream_id: child_ws.clone(),
                    engine_id: "antigravity".into(),
                    stage: None,
                    attached_docs: Vec::new(),
                    prompt: Some("STAY_BUSY long work".into()),
                    bypass: false,
                    permission_mode: Some(PermissionMode::Auto),
                    model: None,
                    effort: None,
                    title: Some("Mid-turn agy".into()),
                },
            )
            .await
            .unwrap();
        let tid = agent.terminal_id.clone();

        // Wait until working AND provider_session_id captured and flushed to SQLite.
        assert!(
            eventually(Duration::from_secs(15), || {
                rt1.pty_agents.snapshot(&tid).is_some_and(|s| {
                    s.agent.state == PtyAgentState::Working
                        && s.agent.provider_session_id.as_deref() == Some(CONV_ID)
                })
            })
            .await,
            "working with captured conversation id"
        );
        // Simulate server stop (keeps PtyAgentRow with working=true), then drop to free ProfileLock.
        rt1.pty_agents.server_stopping();
        rt1.shutdown().await;
        drop(rt1);

        // New server starts up on the same data dir and resumes mid-turn PTY agents.
        let rt2 = open_runtime(root.path(), true).await;
        let _ = rt2.overlay_arrived.send(true);
        resume::resume_after_restart(&rt2.handle).await;

        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("launches.jsonl")).len() >= 2
            })
            .await,
            "relaunch happened after restart"
        );
        let launches = read_jsonl(&log_dir.join("launches.jsonl"));
        let second_argv: Vec<String> = launches[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(
            second_argv
                .windows(2)
                .any(|w| w == ["--conversation", CONV_ID]),
            "relaunch must pass --conversation {CONV_ID}: {second_argv:?}"
        );
        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("submitted.jsonl"))
                    .iter()
                    .any(|v| {
                        v.as_str()
                            .is_some_and(|s| s.contains("Carry on where you left off."))
                    })
            })
            .await,
            "restarted agy agent received and submitted the restart nudge"
        );
        assert_eq!(
            rt2.pty_agents
                .snapshot(&tid)
                .and_then(|s| s.agent.provider_session_id)
                .as_deref(),
            Some(CONV_ID)
        );
        rt2.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn antigravity_concurrent_capture_in_same_worktree_hook_override_and_unknown_tool_ceiling(
    ) {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        // `None` makes each fake-agy process create its own unique PID-based conversation id.
        let fake_agy = install_fake_agy_with_id(root.path(), &log_dir, None);
        let rt = open_runtime(root.path(), true).await;
        let (_main, child_ws, lead) =
            setup_engine_and_workstreams(&rt, root.path(), &fake_agy).await;

        // Spawn two Antigravity agents concurrently in the SAME worktree.
        let req = |title: &str, prompt: &str| SpawnPtyAgentRequest {
            workstream_id: child_ws.clone(),
            engine_id: "antigravity".into(),
            stage: None,
            attached_docs: Vec::new(),
            prompt: Some(prompt.into()),
            bypass: false,
            permission_mode: Some(PermissionMode::Auto),
            model: None,
            effort: None,
            title: Some(title.into()),
        };
        let ac = rt.agent_control();
        let (a1, a2) = tokio::join!(
            ac.spawn_pty_agent(&lead, req("Agy 1", "STAY_BUSY one")),
            ac.spawn_pty_agent(&lead, req("Agy 2", "ASK_UNKNOWN_PERM two")),
        );
        let t1 = a1.unwrap().terminal_id;
        let t2 = a2.unwrap().terminal_id;

        // Both must capture non-null, distinct conversation IDs atomically.
        assert!(
            eventually(Duration::from_secs(15), || {
                let id1 = rt
                    .pty_agents
                    .snapshot(&t1)
                    .and_then(|s| s.agent.provider_session_id);
                let id2 = rt
                    .pty_agents
                    .snapshot(&t2)
                    .and_then(|s| s.agent.provider_session_id);
                matches!((id1, id2), (Some(a), Some(b)) if a != b)
            })
            .await,
            "two concurrent agy agents in the same worktree must claim distinct conversation ids"
        );

        // A hook signal carrying the agent's real conversationId overrides a fallback-captured id.
        rt.agent_control().report_pty_signal(
            &t1,
            &hyprlayer_models::AgentSignal {
                event: "UserPromptSubmit".into(),
                session_id: Some("hook-authoritative-conv".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            rt.pty_agents
                .snapshot(&t1)
                .and_then(|s| s.agent.provider_session_id)
                .as_deref(),
            Some("hook-authoritative-conv")
        );

        // An unknown Antigravity permission prompt ("Allow calling this tool?") fails closed
        // for an Auto-mode caller on Allow, while Deny succeeds.
        let waited = rt
            .agent_control()
            .wait_pty_agent(&lead, &t2, WaitUntil::NeedsYou, 15_000)
            .await
            .unwrap();
        assert_eq!(waited.state, "needs_you");
        let prompt = rt
            .agent_control()
            .read_pty_prompt(&lead, &t2)
            .await
            .expect("unknown tool permission prompt parsed");
        assert_eq!(prompt.kind, ScreenAsk::Permission);
        let err = rt
            .agent_control()
            .answer_prompt(
                &lead,
                PromptAnswer::Screen {
                    terminal_id: t2.clone(),
                    prompt_id: prompt.prompt_id.clone(),
                    option: 1,
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("above what this agent's own auto mode allows"),
            "unknown tool must fail closed for Auto mode, got: {err}"
        );
        rt.agent_control()
            .answer_prompt(
                &lead,
                PromptAnswer::Screen {
                    terminal_id: t2.clone(),
                    prompt_id: prompt.prompt_id.clone(),
                    option: 2,
                },
            )
            .await
            .expect("denying unknown tool prompt succeeds");

        rt.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn antigravity_server_restart_resumes_background_task_waiter_and_preserves_reply_and_status(
    ) {
        let root = tempfile::tempdir().unwrap();
        let log_dir = root.path().join("logs");
        let fake_agy = install_fake_agy(root.path(), &log_dir);

        let rt1 = open_runtime(root.path(), true).await;
        let (_main, child_ws, lead) =
            setup_engine_and_workstreams(&rt1, root.path(), &fake_agy).await;

        let agent = rt1
            .agent_control()
            .spawn_pty_agent(
                &lead,
                SpawnPtyAgentRequest {
                    workstream_id: child_ws.clone(),
                    engine_id: "antigravity".into(),
                    stage: None,
                    attached_docs: Vec::new(),
                    prompt: Some("BG_TASK run cargo".into()),
                    bypass: false,
                    permission_mode: Some(PermissionMode::Auto),
                    model: None,
                    effort: None,
                    title: Some("BG waiter agy".into()),
                },
            )
            .await
            .unwrap();
        let tid = agent.terminal_id.clone();

        // Wait until the turn ends IDLE while waiting on the background task AND session id is captured.
        assert!(
            eventually(Duration::from_secs(15), || {
                rt1.pty_agents.snapshot(&tid).is_some_and(|s| {
                    s.agent.state == PtyAgentState::Idle
                        && s.agent.provider_session_id.as_deref() == Some(CONV_ID)
                        && s.agent
                            .last_reply
                            .as_deref()
                            .is_some_and(|r| r.contains("Waiting on cargo test"))
                })
            })
            .await,
            "agent entered Idle with lastReply and captured conversation id"
        );

        // Report statusLine model/effort/context/mode before shutdown.
        let status_ctx = hyprlayer_models::PtyAgentContext {
            tokens: 55_000,
            window: 1_048_576,
            percent: Some(5),
        };
        rt1.pty_agents.report_status(
            &tid,
            hyprlayer_models::AgentStatusReport {
                model: Some("Gemini 4 Neon (High)".into()),
                effort: Some("high".into()),
                context: Some(status_ctx.clone()),
                session_id: Some(CONV_ID.into()),
                permission_mode: Some("acceptEdits".into()),
            },
        );

        // Simulate server stop while the agent is IDLE waiting on its background task.
        rt1.pty_agents.server_stopping();
        let stored_before_restart = rt1.db.pty_agent(&tid).unwrap().unwrap();
        assert!(!stored_before_restart.working);
        assert_eq!(stored_before_restart.pending_tasks.len(), 1);
        assert_eq!(
            stored_before_restart.pending_tasks[0].label,
            "cargo test -j 4"
        );
        rt1.shutdown().await;
        drop(rt1);

        // Restart #1: agent must resume automatically with the background-work nudge AND preserve
        // lastReply and status even when agy's authenticating statusLine sends nulls.
        let rt2 = open_runtime(root.path(), true).await;
        let _ = rt2.overlay_arrived.send(true);
        resume::resume_after_restart(&rt2.handle).await;

        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("launches.jsonl")).len() >= 2
            })
            .await,
            "background-task waiter relaunched after restart"
        );
        // Simulate agy's startup authenticating statusLine with all None fields.
        rt2.pty_agents
            .report_status(&tid, hyprlayer_models::AgentStatusReport::default());
        let snap = rt2.pty_agents.snapshot(&tid).unwrap();
        assert_eq!(
            snap.agent.status.model.as_deref(),
            Some("Gemini 4 Neon (High)")
        );
        assert_eq!(snap.agent.status.effort.as_deref(), Some("high"));
        assert_eq!(snap.agent.status.context, Some(status_ctx.clone()));
        assert_eq!(
            snap.agent.status.permission_mode.as_deref(),
            Some("acceptEdits")
        );

        // Nudge must name the stopped background work, and the resumed agent finishes cleanly.
        assert!(
            eventually(Duration::from_secs(15), || {
                read_jsonl(&log_dir.join("submitted.jsonl"))
                    .iter()
                    .any(|v| {
                        v.as_str().is_some_and(|s| {
                            s.contains("waiting on background work (cargo test -j 4)")
                                && s.contains("Re-run what you still need and carry on.")
                        })
                    })
            })
            .await,
            "resumed agy agent received background-work nudge"
        );
        assert!(
            eventually(Duration::from_secs(15), || {
                rt2.pty_agents.snapshot(&tid).is_some_and(|s| {
                    s.agent.state == PtyAgentState::Idle
                        && s.agent
                            .last_reply
                            .as_deref()
                            .is_some_and(|r| r.starts_with("reply to:"))
                })
            })
            .await,
            "resumed agent finished its recovery turn cleanly"
        );

        // Restart #2: old pre-restart task-9 was retired, so the now-idle agent stays exited!
        rt2.pty_agents.server_stopping();
        let row_after_recovery = rt2.db.pty_agent(&tid).unwrap().unwrap();
        assert!(!row_after_recovery.working);
        assert!(
            row_after_recovery.pending_tasks.is_empty(),
            "dead pre-restart task must not resurface: {:?}",
            row_after_recovery.pending_tasks
        );
        rt2.shutdown().await;
        drop(rt2);

        let rt3 = open_runtime(root.path(), true).await;
        let _ = rt3.overlay_arrived.send(true);
        resume::resume_after_restart(&rt3.handle).await;
        assert!(rt3.pty_agents.snapshot(&tid).is_none());
        let stopped = rt3.agent_control().list_stopped_pty_agents().await.unwrap();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].terminal_id, tid);
        assert!(stopped[0]
            .last_reply
            .as_deref()
            .is_some_and(|r| r.starts_with("reply to:")));
        assert_eq!(stopped[0].status.context, Some(status_ctx));
        rt3.shutdown().await;
    }
}
