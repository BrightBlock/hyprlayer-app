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
