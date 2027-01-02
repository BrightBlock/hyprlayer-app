use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::SessionEvent;
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache, new_debouncer,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::driver::parsed_to_events;
use super::protocol::{self, ParsedLine};
use crate::contract::files::{notify_to_core, signals_change};
use crate::error::{CoreError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowLaunch {
    pub run_dir: PathBuf,
    pub run_id: String,
    pub task_id: String,
}

pub fn workflow_launch_from_result(content: &str) -> Option<WorkflowLaunch> {
    let mut task_id = None;
    let mut run_dir = None;
    let mut run_id = None;
    for line in content.lines() {
        if let Some((_, rest)) = line.split_once("Task ID:") {
            task_id.get_or_insert_with(|| rest.trim().to_string());
        }
        if let Some((_, rest)) = line.split_once("Transcript dir:") {
            run_dir.get_or_insert_with(|| PathBuf::from(rest.trim()));
        }
        if let Some((_, rest)) = line.split_once("Run ID:") {
            run_id.get_or_insert_with(|| rest.trim().to_string());
        }
    }
    let run_dir = run_dir?;
    let run_id = run_id?;
    let task_id = task_id?;
    if run_dir.file_name().and_then(|n| n.to_str()) != Some(run_id.as_str()) {
        return None;
    }
    Some(WorkflowLaunch {
        run_dir,
        run_id,
        task_id,
    })
}

#[derive(Debug)]
pub struct WorkflowRun {
    pub run_dir: PathBuf,
    pub workflow_tool_use_id: String,
    pub armed_seq: i64,
    offsets: HashMap<PathBuf, u64>,
    opened: HashSet<String>,
    pending_open: HashSet<String>,
    seen_uses: HashSet<String>,
    seen_results: HashSet<String>,
}

#[derive(Debug, Default)]
pub struct WorkflowRuns {
    runs: HashMap<String, WorkflowRun>,
}

impl WorkflowRuns {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        launch: WorkflowLaunch,
        workflow_tool_use_id: String,
        armed_seq: i64,
    ) {
        self.register_seeded(
            launch,
            workflow_tool_use_id,
            armed_seq,
            HashSet::new(),
            HashSet::new(),
        );
    }

    pub fn register_seeded(
        &mut self,
        launch: WorkflowLaunch,
        workflow_tool_use_id: String,
        armed_seq: i64,
        seen_uses: HashSet<String>,
        seen_results: HashSet<String>,
    ) -> bool {
        let mut inserted = false;
        self.runs.entry(launch.run_id).or_insert_with(|| {
            inserted = true;
            WorkflowRun {
                run_dir: launch.run_dir,
                workflow_tool_use_id,
                armed_seq,
                offsets: HashMap::new(),
                opened: HashSet::new(),
                pending_open: HashSet::new(),
                seen_uses,
                seen_results,
            }
        });
        inserted
    }

    pub fn retain_armed_below(&mut self, cutoff: i64) {
        self.runs.retain(|_, run| run.armed_seq < cutoff);
    }

    pub fn len(&self) -> usize {
        self.runs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub fn read_tick(&mut self) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        for (run_id, run) in self.runs.iter_mut() {
            run.read_tick(run_id, &mut events);
        }
        events
    }
}

impl WorkflowRun {
    fn read_tick(&mut self, run_id: &str, events: &mut Vec<SessionEvent>) {
        self.read_journal(run_id, events);
        self.drain_known_agents(run_id, events);
    }

    fn read_journal(&mut self, run_id: &str, events: &mut Vec<SessionEvent>) {
        let path = self.run_dir.join("journal.jsonl");
        let Some(lines) = read_new_lines(&path, &mut self.offsets) else {
            return;
        };
        for line in &lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(agent_id) = v.get("agentId").and_then(Value::as_str) else {
                continue;
            };
            match v.get("type").and_then(Value::as_str) {
                Some("started") => {
                    if !self.opened.contains(agent_id) {
                        self.pending_open.insert(agent_id.to_string());
                        self.drain_one(run_id, agent_id, events);
                    }
                }
                Some("result") => {
                    self.drain_one(run_id, agent_id, events);
                    let result = v.get("result").and_then(Value::as_str).unwrap_or_default();
                    self.close(run_id, agent_id, result, events);
                }
                _ => {}
            }
        }
    }

    fn drain_known_agents(&mut self, run_id: &str, events: &mut Vec<SessionEvent>) {
        let agent_ids: Vec<String> = self
            .opened
            .iter()
            .chain(self.pending_open.iter())
            .cloned()
            .collect();
        for agent_id in agent_ids {
            self.drain_one(run_id, &agent_id, events);
        }
    }

    fn drain_one(&mut self, run_id: &str, agent_id: &str, events: &mut Vec<SessionEvent>) {
        let path = self.run_dir.join(format!("agent-{agent_id}.jsonl"));
        let Some(lines) = read_new_lines(&path, &mut self.offsets) else {
            return;
        };
        let parent_id = format!("wf:{run_id}:{agent_id}");
        for line in &lines {
            let prompt = is_prompt_line(line);
            if prompt && self.pending_open.contains(agent_id) {
                let label =
                    agent_label_from_prompt_line(line).unwrap_or_else(|| agent_id.to_string());
                self.open(run_id, agent_id, label, events);
            }
            events.extend(keep_new_tool_events(
                parse_agent_line(line, &parent_id, prompt),
                &self.seen_uses,
                &self.seen_results,
            ));
        }
    }

    fn open(
        &mut self,
        run_id: &str,
        agent_id: &str,
        label: String,
        events: &mut Vec<SessionEvent>,
    ) {
        self.pending_open.remove(agent_id);
        let tool_id = format!("wf:{run_id}:{agent_id}");
        if self.opened.insert(agent_id.to_string()) && !self.seen_uses.contains(&tool_id) {
            events.push(SessionEvent::ToolUse {
                id: tool_id,
                name: "Agent".into(),
                input: json!({ "description": label }).to_string(),
                parent_id: Some(self.workflow_tool_use_id.clone()),
            });
        }
    }

    fn close(
        &mut self,
        run_id: &str,
        agent_id: &str,
        result: &str,
        events: &mut Vec<SessionEvent>,
    ) {
        let tool_id = format!("wf:{run_id}:{agent_id}");
        if !self.opened.contains(agent_id) {
            self.open(run_id, agent_id, agent_id.to_string(), events);
        }
        if !self.seen_results.contains(&tool_id) {
            events.push(SessionEvent::ToolResult {
                tool_use_id: tool_id,
                content: result.to_string(),
                is_error: false,
                parent_id: Some(self.workflow_tool_use_id.clone()),
            });
        }
        self.opened.remove(agent_id);
        self.pending_open.remove(agent_id);
    }
}

#[derive(Debug, Default)]
pub struct SessionWorkflows {
    pub runs: WorkflowRuns,
    armed: Option<(WorkflowWatch, Arc<Notify>)>,
}

impl SessionWorkflows {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    pub fn arm(
        &mut self,
        workflows_dir: &Path,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(Arc<Notify>, bool)> {
        if let Some((_, notify)) = &self.armed {
            return Ok((notify.clone(), false));
        }
        let (watch, notify) = watch_workflows(workflows_dir, on_change)?;
        self.armed = Some((watch, notify.clone()));
        Ok((notify, true))
    }

    pub fn attach_reader(&mut self, handle: JoinHandle<()>) {
        match &mut self.armed {
            Some((watch, _)) => watch.attach_reader(handle),
            None => handle.abort(),
        }
    }
}

pub struct WorkflowWatch {
    _debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
    reader: Option<JoinHandle<()>>,
}

impl WorkflowWatch {
    pub fn attach_reader(&mut self, handle: JoinHandle<()>) {
        if let Some(old) = self.reader.replace(handle) {
            old.abort();
        }
    }
}

impl Drop for WorkflowWatch {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            reader.abort();
        }
    }
}

impl std::fmt::Debug for WorkflowWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowWatch")
            .field("reader", &self.reader.is_some())
            .finish_non_exhaustive()
    }
}

pub fn watch_workflows(
    workflows_dir: &Path,
    on_change: Box<dyn Fn() + Send + Sync>,
) -> Result<(WorkflowWatch, Arc<Notify>)> {
    std::fs::create_dir_all(workflows_dir).map_err(CoreError::Io)?;

    let notify = Arc::new(Notify::new());
    let signal = notify.clone();
    let mut debouncer = new_debouncer(
        Duration::from_millis(300),
        None,
        move |result: DebounceEventResult| {
            if let Ok(events) = result {
                handle_batch(&events, &signal, on_change.as_ref());
            }
        },
    )
    .map_err(notify_to_core)?;
    debouncer
        .watch(workflows_dir, RecursiveMode::Recursive)
        .map_err(notify_to_core)?;

    Ok((
        WorkflowWatch {
            _debouncer: debouncer,
            reader: None,
        },
        notify,
    ))
}

fn handle_batch(events: &[DebouncedEvent], signal: &Notify, on_change: &(dyn Fn() + Send + Sync)) {
    if batch_signals_change(events) {
        signal.notify_one();
        on_change();
    }
}

fn batch_signals_change(events: &[DebouncedEvent]) -> bool {
    events.iter().any(|event| signals_change(&event.kind))
}

fn read_new_lines(path: &Path, offsets: &mut HashMap<PathBuf, u64>) -> Option<Vec<String>> {
    let mut file = File::open(path).ok()?;
    let start = offsets.get(path).copied().unwrap_or(0);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let Some(last_newline) = buf.iter().rposition(|&b| b == b'\n') else {
        return Some(Vec::new());
    };
    let consumed = last_newline as u64 + 1;
    let text = String::from_utf8_lossy(&buf[..consumed as usize]);
    let lines = text
        .lines()
        .map(str::to_string)
        .filter(|l| !l.trim().is_empty())
        .collect();
    offsets.insert(path.to_path_buf(), start + consumed);
    Some(lines)
}

fn parse_agent_line(line: &str, parent_id: &str, is_prompt_line: bool) -> Vec<SessionEvent> {
    if is_prompt_line || is_attachment_line(line) {
        return Vec::new();
    }
    parsed_to_events(stamp_parent(protocol::parse_line(line), parent_id))
}

fn keep_new_tool_events(
    events: Vec<SessionEvent>,
    seen_uses: &HashSet<String>,
    seen_results: &HashSet<String>,
) -> Vec<SessionEvent> {
    events
        .into_iter()
        .filter(|event| match event {
            SessionEvent::ToolUse { id, .. } => !seen_uses.contains(id),
            SessionEvent::ToolResult { tool_use_id, .. } => !seen_results.contains(tool_use_id),
            _ => false,
        })
        .collect()
}

fn is_attachment_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .is_some_and(|v| v.get("type").and_then(Value::as_str) == Some("attachment"))
}

fn is_prompt_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .is_some_and(|v| matches!(v.get("parentUuid"), Some(Value::Null)))
}

fn stamp_parent(parsed: ParsedLine, parent_id: &str) -> ParsedLine {
    match parsed {
        ParsedLine::Assistant {
            blocks,
            context_tokens,
            error,
            ..
        } => ParsedLine::Assistant {
            blocks,
            context_tokens,
            parent_id: Some(parent_id.to_string()),
            error,
        },
        ParsedLine::User {
            blocks,
            uuid,
            is_replay,
            is_synthetic,
            origin,
            ..
        } => ParsedLine::User {
            blocks,
            parent_id: Some(parent_id.to_string()),
            uuid,
            is_replay,
            is_synthetic,
            origin,
        },
        other => other,
    }
}

fn agent_label_from_prompt_line(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    let content = v.get("message")?.get("content")?.as_str()?;
    Some(agent_label(content))
}

fn agent_label(prompt: &str) -> String {
    let prompt = prompt.trim();
    let mut lines = prompt.lines();
    let first = lines.next().unwrap_or("");
    let after_blank = lines
        .skip_while(|l| !l.trim().is_empty())
        .find(|l| !l.trim().is_empty());
    truncate_label(after_blank.unwrap_or(first))
}

const LABEL_MAX_CHARS: usize = 200;

fn truncate_label(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= LABEL_MAX_CHARS {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(LABEL_MAX_CHARS).collect();
        format!("{truncated}…")
    }
}
