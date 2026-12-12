//! A Claude Code session `.jsonl` read incrementally from where the last read stopped, tracking
//! background `Bash` commands, `Monitor` watches, `TaskStop` cancellations, `<task-notification>`
//! completions, and the task list its TodoWrite and Task* tools keep.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use hyprlayer_models::{AgentTask, SessionEvent, TaskProgress};
use memchr::memmem;
use serde_json::Value;

use crate::task_list::EventFold;

const LABEL_CHARS: usize = 80;
const MAX_TOOL_LABELS: usize = 256;

/// Only lines mentioning a tool call, background task id, or task notification are parsed as JSON.
const MARKERS: [&[u8]; 5] = [
    b"\"tool_use\"",
    b"backgroundTaskId",
    b"\"taskId\"",
    b"\"task_id\"",
    b"<task-notification>",
];
/// Parsed only while a task-list call waits on its result.
const RESULT_MARKER: &[u8] = b"\"tool_result\"";
const LIST_TOOLS: [&str; 4] = ["TodoWrite", "TaskCreate", "TaskUpdate", "TaskList"];
/// A resume's backlog is scanned for these alone: only the task list is rebuilt from it.
const LIST_MARKERS: [&[u8]; 4] = [
    b"\"TodoWrite\"",
    b"\"TaskCreate\"",
    b"\"TaskUpdate\"",
    b"\"TaskList\"",
];

#[derive(Default)]
pub(crate) struct ClaudeTaskTail {
    path: Option<PathBuf>,
    offset: u64,
    /// `tool_use_id` -> `(tool_name, label)` remembered until the matching `tool_result` lands.
    tool_labels: HashMap<String, (String, String)>,
    /// Task ids already seen completed/stopped so a later `tool_result` carrying `backgroundTaskId`
    /// never re-adds a fast-finishing task.
    finished: HashSet<String>,
    /// The task list folded over the main thread's calls, as a composer session folds its events.
    list: EventFold,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ClaudeTaskDelta {
    pub started: Vec<AgentTask>,
    pub stopped: Vec<String>,
    /// The transcript's task list as this read leaves it: the whole of it, changed or not.
    pub list: Option<TaskProgress>,
}

impl ClaudeTaskDelta {
    pub(crate) fn apply(
        self,
        pending: &mut Vec<AgentTask>,
        dead: &HashSet<String>,
        finished: &mut HashSet<String>,
    ) {
        for id in self.stopped {
            finished.insert(id.clone());
            pending.retain(|task| task.id != id);
        }
        for task in self.started {
            if !dead.contains(&task.id)
                && !finished.contains(&task.id)
                && !pending.iter().any(|existing| existing.id == task.id)
            {
                pending.push(task);
            }
        }
    }
}

impl ClaudeTaskTail {
    /// Starts at the current EOF of an existing transcript so a resumed process never resurrects
    /// pre-restart background tasks that died with the previous process. The task list, which
    /// does outlive the process, is folded from the lines before it, so the first read reports it.
    pub(crate) fn from_existing(path: &Path) -> Self {
        let offset = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut tail = Self {
            path: Some(path.to_path_buf()),
            offset,
            ..Self::default()
        };
        if let Err(e) = tail.fold_list_backlog(path, offset) {
            tracing::debug!("claude transcript {} unread: {e}", path.display());
        }
        // The process that wrote the backlog is gone, and so is any turn it left open.
        tail.list.end_turn();
        tail
    }

    /// The task list over the transcript's first `end` bytes; nothing else is folded.
    fn fold_list_backlog(&mut self, path: &Path, end: u64) -> std::io::Result<()> {
        let mut reader = BufReader::new(std::fs::File::open(path)?.take(end));
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            let listed = LIST_MARKERS
                .iter()
                .any(|m| memmem::find(&line, m).is_some())
                || (self.list.awaiting() && memmem::find(&line, RESULT_MARKER).is_some());
            if listed {
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    self.fold_list_record(&value);
                }
            }
            line.clear();
        }
        Ok(())
    }

    fn fold_list_record(&mut self, value: &Value) {
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => self.fold_list_calls(value),
            Some("user") => self.fold_list_results(value),
            _ => {}
        }
    }

    /// Reads whole lines past the last read; a half-written last line waits for the next call.
    pub(crate) fn read(&mut self, path: &Path) -> std::io::Result<ClaudeTaskDelta> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
            self.restart();
        }
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() < self.offset {
            self.restart();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut delta = ClaudeTaskDelta::default();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            self.offset += n as u64;
            let marked = MARKERS.iter().any(|m| memmem::find(&line, m).is_some())
                || (self.list.awaiting() && memmem::find(&line, RESULT_MARKER).is_some());
            if !marked {
                continue;
            }
            if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                self.fold_record(&value, &mut delta);
            }
        }
        delta.list = self.list.tasks().progress();
        Ok(delta)
    }

    /// `read` at a turn's end (`Stop`, `StopFailure`, `Interrupt`): what still waits on a result
    /// gets none.
    pub(crate) fn read_turn_end(&mut self, path: &Path) -> std::io::Result<ClaudeTaskDelta> {
        let mut delta = self.read(path)?;
        self.list.end_turn();
        delta.list = self.list.tasks().progress();
        Ok(delta)
    }

    /// A new or rewritten transcript: everything read from the old one goes.
    fn restart(&mut self) {
        self.offset = 0;
        self.tool_labels.clear();
        self.finished.clear();
        self.list = EventFold::default();
    }

    fn fold_record(&mut self, value: &Value, delta: &mut ClaudeTaskDelta) {
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                self.remember_tool_uses(value);
                self.fold_list_calls(value);
            }
            Some("user") => {
                self.fold_list_results(value);
                self.fold_tool_result(value, delta);
                if let Some(text) = value
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                {
                    self.fold_task_notification(text, delta);
                }
            }
            Some("queue-operation")
                if matches!(
                    value.get("operation").and_then(Value::as_str),
                    Some("enqueue" | "add")
                ) =>
            {
                if let Some(text) = value.get("content").and_then(Value::as_str) {
                    self.fold_task_notification(text, delta);
                }
            }
            _ => {}
        }
    }

    fn remember_tool_uses(&mut self, value: &Value) {
        let Some(blocks) = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let (Some(id), Some(name)) = (
                block.get("id").and_then(Value::as_str),
                block.get("name").and_then(Value::as_str),
            ) else {
                continue;
            };
            if !matches!(name, "Bash" | "Monitor" | "TaskStop") {
                continue;
            }
            if self.tool_labels.len() >= MAX_TOOL_LABELS {
                self.tool_labels.clear();
            }
            let label = task_label(name, block.get("input"));
            self.tool_labels
                .insert(id.to_string(), (name.to_string(), label));
        }
    }

    fn fold_list_calls(&mut self, value: &Value) {
        let calls = content_blocks(value)
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .filter_map(|b| {
                let name = b.get("name")?.as_str().filter(|n| LIST_TOOLS.contains(n))?;
                Some(SessionEvent::ToolUse {
                    id: b.get("id")?.as_str()?.to_string(),
                    name: name.to_string(),
                    input: b.get("input").map(Value::to_string).unwrap_or_default(),
                    parent_id: None,
                })
            });
        for call in calls {
            self.list.apply(&call);
        }
    }

    fn fold_list_results(&mut self, value: &Value) {
        if !self.list.awaiting() {
            return;
        }
        let results = content_blocks(value)
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            .filter_map(|b| {
                Some(SessionEvent::ToolResult {
                    tool_use_id: b.get("tool_use_id")?.as_str()?.to_string(),
                    content: result_text(b.get("content")),
                    is_error: b.get("is_error").and_then(Value::as_bool) == Some(true),
                    parent_id: None,
                })
            });
        for result in results {
            self.list.apply(&result);
        }
    }

    fn fold_tool_result(&mut self, value: &Value, delta: &mut ClaudeTaskDelta) {
        let Some(tr) = value.get("toolUseResult").and_then(Value::as_object) else {
            return;
        };
        let tool_use_id = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .and_then(|blocks| {
                blocks.iter().find_map(|b| {
                    (b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .then(|| b.get("tool_use_id")?.as_str())
                        .flatten()
                })
            });
        let remembered = tool_use_id.and_then(|id| self.tool_labels.remove(id));
        let (tool_name, remembered_label) = match remembered {
            Some((name, label)) => (Some(name), Some(label)),
            None => (None, None),
        };

        if let Some(id) = tr
            .get("backgroundTaskId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.record_started(
                delta,
                AgentTask {
                    id: id.to_string(),
                    label: remembered_label
                        .clone()
                        .unwrap_or_else(|| "background command".to_string()),
                },
            );
        }

        let is_monitor = tool_name.as_deref() == Some("Monitor")
            || (tr.contains_key("taskId")
                && (tr.contains_key("timeoutMs") || tr.contains_key("persistent")));
        if is_monitor {
            if let Some(id) = tr
                .get("taskId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.record_started(
                    delta,
                    AgentTask {
                        id: id.to_string(),
                        label: remembered_label
                            .clone()
                            .unwrap_or_else(|| "Monitor".to_string()),
                    },
                );
            }
        }

        let is_stop = tool_name.as_deref() == Some("TaskStop")
            || tr
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("Successfully stopped task:"));
        if is_stop {
            if let Some(id) = tr
                .get("task_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.record_stopped(delta, id);
            }
        }
    }

    fn record_started(&self, delta: &mut ClaudeTaskDelta, task: AgentTask) {
        if self.finished.contains(&task.id) {
            return;
        }
        if !delta.started.iter().any(|t| t.id == task.id) {
            delta.started.push(task);
        }
    }

    fn record_stopped(&mut self, delta: &mut ClaudeTaskDelta, id: &str) {
        self.finished.insert(id.to_string());
        delta.started.retain(|t| t.id != id);
        if !delta.stopped.iter().any(|existing| existing == id) {
            delta.stopped.push(id.to_string());
        }
    }

    fn fold_task_notification(&mut self, text: &str, delta: &mut ClaudeTaskDelta) {
        if !text.contains("<task-notification>") {
            return;
        }
        let terminal_status = xml_tag(text, "status")
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("running"));
        let terminal_monitor = xml_tag(text, "event").is_some_and(|ev| {
            ev.contains("[Monitor expired")
                || ev.contains("[Monitor ended")
                || ev.contains("[Monitor stopped")
        });
        if !(terminal_status || terminal_monitor) {
            return;
        }
        for id in xml_tags(text, "task-id") {
            let id = id.trim();
            if !id.is_empty() && !id.starts_with("__orphan_summary__") {
                self.record_stopped(delta, id);
            }
        }
    }
}

fn content_blocks(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// A `tool_result`'s content: a string, or text blocks joined.
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Extracts a concise human-readable label for a Claude `Bash` or `Monitor` tool call.
pub fn task_label(tool_name: &str, input: Option<&Value>) -> String {
    let raw = input
        .and_then(|i| {
            i.get("description")
                .and_then(Value::as_str)
                .or_else(|| i.get("command").and_then(Value::as_str))
        })
        .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(|s| s.chars().take(LABEL_CHARS).collect::<String>());
    match (tool_name, raw) {
        ("Monitor", Some(desc)) => format!("Monitor: {desc}"),
        ("Monitor", None) => "Monitor".to_string(),
        (_, Some(desc)) => desc,
        (_, None) => "background command".to_string(),
    }
}

fn xml_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    xml_tags(text, tag).into_iter().next()
}

fn xml_tags<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut rest = text;
    let mut out = Vec::new();
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            break;
        };
        out.push(&after_open[..end]);
        rest = &after_open[end + close.len()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODO_IN_PROGRESS: &str =
        include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl");
    const TODO_DONE: &str =
        include_str!("../../../tests/fixtures/pty_tasks/claude_todo_done.jsonl");
    const NO_TASKS: &str = include_str!("../../../tests/fixtures/pty_tasks/claude_no_tasks.jsonl");
    const TASK_TOOLS: &str =
        include_str!("../../../tests/fixtures/pty_tasks/claude_task_tools.jsonl");
    const RESUME: &str = include_str!("../../../tests/fixtures/pty_tasks/claude_resume.jsonl");

    fn append(path: &Path, body: &str) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    }

    fn progress(list: Option<TaskProgress>) -> Option<(u32, u32, Option<String>)> {
        list.map(|p| (p.done, p.total, p.active))
    }

    #[test]
    fn a_task_create_still_awaiting_at_turn_end_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        append(&path, &format!("{}\n", TASK_TOOLS.lines().next().unwrap()));
        let mut tail = ClaudeTaskTail::default();
        assert_eq!(progress(tail.read(&path).unwrap().list), Some((0, 2, None)));
        assert_eq!(progress(tail.read_turn_end(&path).unwrap().list), None);
    }

    #[test]
    fn a_resumed_tail_drops_a_task_create_the_last_process_never_finished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut lines = TASK_TOOLS.lines();
        let calls = lines.next().unwrap();
        let first_result = lines.next().unwrap();
        append(&path, &format!("{calls}\n{first_result}\n"));
        let mut tail = ClaudeTaskTail::from_existing(&path);
        assert_eq!(
            progress(tail.read(&path).unwrap().list),
            Some((0, 1, None)),
            "toolu_21's result never came: its process is gone"
        );
    }

    #[test]
    fn todo_write_in_progress_then_all_done_reads_forward() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        append(&path, TODO_IN_PROGRESS);
        let mut tail = ClaudeTaskTail::default();
        let first = tail.read(&path).unwrap();
        assert_eq!(
            progress(first.list),
            Some((1, 3, Some("Fix the warnings".into()))),
            "a subagent's TodoWrite stays out of the list"
        );
        let again = tail.read(&path).unwrap();
        assert!(again.started.is_empty(), "nothing new");
        assert_eq!(
            progress(again.list),
            Some((1, 3, Some("Fix the warnings".into()))),
            "each read hands out the whole list"
        );
        append(&path, TODO_DONE);
        assert_eq!(progress(tail.read(&path).unwrap().list), Some((3, 3, None)));
    }

    #[test]
    fn a_resumed_tail_rebuilds_the_list_from_the_top_but_not_the_dead_background_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        append(&path, RESUME);
        let mut tail = ClaudeTaskTail::from_existing(&path);
        let first = tail.read(&path).unwrap();
        assert_eq!(
            progress(first.list.clone()),
            Some((2, 3, Some("Open the PR".into()))),
            "the first signal after a restart reports the list as it stood"
        );
        assert!(
            first.started.is_empty(),
            "a pre-restart background task stays dead"
        );
        assert!(
            tail.read(&path).unwrap().started.is_empty(),
            "nor on the next read"
        );
        append(&path, TODO_DONE);
        assert_eq!(
            progress(tail.read(&path).unwrap().list),
            Some((3, 3, None)),
            "then it tails from the end"
        );
    }

    #[test]
    fn a_transcript_without_a_task_list_leaves_tasks_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        append(&path, NO_TASKS);
        let delta = ClaudeTaskTail::default().read(&path).unwrap();
        assert_eq!(delta.list, None);
        assert!(delta.started.is_empty());
    }

    #[test]
    fn task_create_takes_its_id_from_a_result_read_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut lines = TASK_TOOLS.lines();
        append(&path, &format!("{}\n", lines.next().unwrap()));
        let mut tail = ClaudeTaskTail::default();
        assert_eq!(
            progress(tail.read(&path).unwrap().list),
            Some((0, 2, None)),
            "a call counts before its result names its id"
        );
        append(
            &path,
            &(lines.map(|l| format!("{l}\n")).collect::<String>()),
        );
        assert_eq!(
            progress(tail.read(&path).unwrap().list),
            Some((1, 2, Some("Test the reader".into()))),
            "the results' ids replace the pending keys, so updates land on them"
        );
    }

    #[test]
    fn a_missing_transcript_is_an_error_the_caller_ignores_and_a_new_one_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut tail = ClaudeTaskTail::default();
        assert!(tail.read(&dir.path().join("gone.jsonl")).is_err());
        let old = dir.path().join("old.jsonl");
        append(&old, TODO_IN_PROGRESS);
        tail.read(&old).unwrap();
        let fresh = dir.path().join("fresh.jsonl");
        append(&fresh, NO_TASKS);
        assert_eq!(
            tail.read(&fresh).unwrap().list,
            None,
            "a cleared session's list empties"
        );
    }

    #[test]
    fn claude_task_tail_tracks_bash_monitor_task_stop_and_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let write = |lines: &[serde_json::Value]| {
            let body = lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
        };

        // Start a background Bash command and a Monitor watch.
        write(&[
            serde_json::json!({
                "type": "assistant",
                "message": { "content": [
                    { "type": "tool_use", "id": "tu-1", "name": "Bash", "input": { "command": "cargo test -j 4", "description": "Run cargo test", "run_in_background": true } },
                    { "type": "tool_use", "id": "tu-2", "name": "Monitor", "input": { "command": "watch-ci", "description": "CI status" } }
                ] }
            }),
            serde_json::json!({
                "type": "user",
                "toolUseResult": { "backgroundTaskId": "b111" },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-1", "content": "running" }] }
            }),
            serde_json::json!({
                "type": "user",
                "toolUseResult": { "taskId": "m222", "timeoutMs": 1800000, "persistent": false },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-2", "content": "Monitor started" }] }
            }),
        ]);

        let mut tail = ClaudeTaskTail::default();
        let mut pending = Vec::new();
        let dead = HashSet::new();
        let mut finished = HashSet::new();
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert_eq!(
            pending,
            vec![
                AgentTask {
                    id: "b111".into(),
                    label: "Run cargo test".into(),
                },
                AgentTask {
                    id: "m222".into(),
                    label: "Monitor: CI status".into(),
                },
            ]
        );

        // An intermediate Monitor event does NOT remove m222.
        write(&[serde_json::json!({
            "type": "queue-operation",
            "operation": "enqueue",
            "content": "<task-notification>\n<task-id>m222</task-id>\n<summary>Monitor event</summary>\n<event>build started</event>\n</task-notification>"
        })]);
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert_eq!(pending.len(), 2);

        // Bash completion removes b111; Monitor expiry removes m222.
        write(&[
            serde_json::json!({
                "type": "queue-operation",
                "operation": "enqueue",
                "content": "<task-notification>\n<task-id>b111</task-id>\n<status>completed</status>\n</task-notification>"
            }),
            serde_json::json!({
                "type": "user",
                "message": { "content": "<task-notification>\n<task-id>m222</task-id>\n<event>[Monitor expired after 30m with 1 event delivered. Re-arm it if you still need the watch.]</event>\n</task-notification>" }
            }),
        ]);
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert!(pending.is_empty(), "{pending:?}");

        // TaskStop removes a started task immediately.
        write(&[
            serde_json::json!({
                "type": "user",
                "toolUseResult": { "backgroundTaskId": "b333" },
                "message": { "content": [] }
            }),
            serde_json::json!({
                "type": "user",
                "toolUseResult": { "task_id": "b333", "message": "Successfully stopped task: b333" },
                "message": { "content": [] }
            }),
        ]);
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert!(pending.is_empty(), "{pending:?}");
    }

    #[test]
    fn completion_before_start_does_not_readd_finished_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let append = |lines: &[serde_json::Value]| {
            let body = lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
        };

        // Case 1: fast-finishing task writes <task-notification> before tool_result in the same read.
        append(&[
            serde_json::json!({
                "type": "queue-operation",
                "operation": "enqueue",
                "content": "<task-notification>\n<task-id>fast-1</task-id>\n<status>completed</status>\n</task-notification>"
            }),
            serde_json::json!({
                "type": "user",
                "toolUseResult": { "backgroundTaskId": "fast-1" },
                "message": { "content": [] }
            }),
        ]);
        let mut tail = ClaudeTaskTail::default();
        let mut pending = Vec::new();
        let dead = HashSet::new();
        let mut finished = HashSet::new();
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert!(
            pending.is_empty(),
            "same-read fast task stayed pending: {pending:?}"
        );
        assert!(finished.contains("fast-1"));

        // Case 2: completion lands in read 1, then tool_result arrives in read 2.
        append(&[serde_json::json!({
            "type": "queue-operation",
            "operation": "enqueue",
            "content": "<task-notification>\n<task-id>fast-2</task-id>\n<status>completed</status>\n</task-notification>"
        })]);
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        append(&[serde_json::json!({
            "type": "user",
            "toolUseResult": { "backgroundTaskId": "fast-2" },
            "message": { "content": [] }
        })]);
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &dead, &mut finished);
        assert!(
            pending.is_empty(),
            "cross-read fast task stayed pending: {pending:?}"
        );
        assert!(finished.contains("fast-2"));
    }

    #[test]
    fn from_existing_skips_pre_restart_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let old = serde_json::json!({
            "type": "user",
            "toolUseResult": { "backgroundTaskId": "old-task" },
            "message": { "content": [] }
        });
        std::fs::write(&path, format!("{old}\n")).unwrap();

        let mut tail = ClaudeTaskTail::from_existing(&path);
        let mut pending = Vec::new();
        let mut finished = HashSet::new();
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &HashSet::new(), &mut finished);
        assert!(pending.is_empty());

        let fresh = serde_json::json!({
            "type": "user",
            "toolUseResult": { "backgroundTaskId": "new-task" },
            "message": { "content": [] }
        });
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{fresh}\n").as_bytes()).unwrap();
        tail.read(&path)
            .unwrap()
            .apply(&mut pending, &HashSet::new(), &mut finished);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "new-task");
    }
}
