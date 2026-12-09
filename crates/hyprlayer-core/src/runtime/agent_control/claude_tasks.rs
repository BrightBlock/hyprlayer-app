//! A Claude Code session `.jsonl` read incrementally from where the last read stopped, tracking
//! background `Bash` commands, `Monitor` watches, `TaskStop` cancellations, and `<task-notification>`
//! completions.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use hyprlayer_models::AgentTask;
use memchr::memmem;
use serde_json::Value;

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

#[derive(Default)]
pub(crate) struct ClaudeTaskTail {
    path: Option<PathBuf>,
    offset: u64,
    /// `tool_use_id` -> `(tool_name, label)` remembered until the matching `tool_result` lands.
    tool_labels: HashMap<String, (String, String)>,
    /// Task ids already seen completed/stopped so a later `tool_result` carrying `backgroundTaskId`
    /// never re-adds a fast-finishing task.
    finished: HashSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ClaudeTaskDelta {
    pub started: Vec<AgentTask>,
    pub stopped: Vec<String>,
}

impl ClaudeTaskDelta {
    pub(crate) fn is_empty(&self) -> bool {
        self.started.is_empty() && self.stopped.is_empty()
    }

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
    /// pre-restart background tasks that died with the previous process.
    pub(crate) fn from_existing(path: &Path) -> Self {
        let offset = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Self {
            path: Some(path.to_path_buf()),
            offset,
            tool_labels: HashMap::new(),
            finished: HashSet::new(),
        }
    }

    /// Reads whole lines past the last read; a half-written last line waits for the next call.
    pub(crate) fn read(&mut self, path: &Path) -> std::io::Result<ClaudeTaskDelta> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
            self.offset = 0;
            self.tool_labels.clear();
            self.finished.clear();
        }
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
            self.tool_labels.clear();
            self.finished.clear();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut delta = ClaudeTaskDelta::default();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(delta);
            }
            self.offset += n as u64;
            if !MARKERS.iter().any(|m| memmem::find(&line, m).is_some()) {
                continue;
            }
            if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                self.fold_record(&value, &mut delta);
            }
        }
    }

    fn fold_record(&mut self, value: &Value, delta: &mut ClaudeTaskDelta) {
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => self.remember_tool_uses(value),
            Some("user") => {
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
