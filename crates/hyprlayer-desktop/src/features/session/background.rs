//! `backgroundTask.ts`: spawns whose work outlives their launch ack, open until a task update,
//! a stop, a completed output read, or a relaunch closes them.

use std::collections::HashMap;

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use serde::Serialize;
use serde_json::Value;

use super::tools::parse_input;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Agent,
    Workflow,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    Running,
    Awaiting,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub task_id: Option<String>,
    pub tool_use_id: String,
    pub kind: Kind,
    pub label: String,
    pub command: String,
    pub status: TaskStatus,
}

fn field_in(obj: Option<&serde_json::Map<String, Value>>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| match obj?.get(*k)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

fn field(input: &str, keys: &[&str]) -> String {
    field_in(parse_input(input).as_ref(), keys)
}

fn first_line(value: &str) -> String {
    let trimmed = value.trim();
    match trimmed.split_once('\n') {
        Some((head, _)) => format!("{} …", head.trim()),
        None => trimmed.to_string(),
    }
}

fn spawned_task_id(content: &str) -> Option<String> {
    let after = |marker: &str| {
        content
            .split_once(marker)
            .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_string))
    };
    after("Command running in background with ID:")
        .map(|id| id.trim_end_matches('.').to_string())
        .or_else(|| after("Task ID:"))
}

/// `isBackgroundSpawn`: an agent backgrounds unless told not to; Bash is the other way round.
pub fn is_spawn(name: &str, input: &str) -> bool {
    match name {
        "Workflow" => true,
        "Agent" | "Task" => {
            parse_input(input).and_then(|o| o.get("run_in_background").cloned())
                != Some(Value::Bool(false))
        }
        "Bash" => {
            parse_input(input).and_then(|o| o.get("run_in_background").cloned())
                == Some(Value::Bool(true))
        }
        _ => false,
    }
}

/// `backgroundTasksFromItems`, in spawn order.
pub fn tasks(items: &[TranscriptItem]) -> Vec<Task> {
    let mut open: Vec<Task> = Vec::new();
    let mut ids: HashMap<String, String> = HashMap::new();
    let close =
        |open: &mut Vec<Task>, tool_use_id: &str| open.retain(|t| t.tool_use_id != tool_use_id);
    for item in items {
        match &item.kind {
            ItemKind::TaskUpdate {
                task_id,
                tool_use_id,
                status,
            } if status != "running" => {
                if let Some(id) = tool_use_id.clone().or_else(|| ids.get(task_id).cloned()) {
                    close(&mut open, &id);
                    ids.remove(task_id);
                }
            }
            ItemKind::Relaunched { .. } | ItemKind::Exit { .. } => {
                open.clear();
                ids.clear();
            }
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result,
                parent_id: None,
                ..
            } => {
                let ok = result.as_ref().filter(|r| !r.is_error);
                if is_spawn(name, input) {
                    if result.as_ref().is_some_and(|r| r.is_error) {
                        continue;
                    }
                    if !open.iter().any(|t| &t.tool_use_id == tool_use_id) {
                        let obj = parse_input(input);
                        let (desc, cmd) = (
                            field_in(obj.as_ref(), &["description"]),
                            field_in(obj.as_ref(), &["command"]),
                        );
                        let kind = if matches!(name.as_str(), "Agent" | "Task") {
                            field_in(obj.as_ref(), &["subagent_type"])
                        } else {
                            String::new()
                        };
                        let label = match (kind.is_empty(), desc.is_empty()) {
                            (false, false) => format!("{kind}: {desc}"),
                            (false, true) => kind,
                            (true, false) => desc,
                            (true, true) => first_line(&cmd),
                        };
                        open.push(Task {
                            task_id: None,
                            tool_use_id: tool_use_id.clone(),
                            kind: match name.as_str() {
                                "Bash" => Kind::Shell,
                                "Workflow" => Kind::Workflow,
                                _ => Kind::Agent,
                            },
                            label,
                            command: cmd,
                            status: TaskStatus::Running,
                        });
                    }
                    if let Some(task_id) = ok.and_then(|r| spawned_task_id(&r.content)) {
                        if let Some(task) = open
                            .iter_mut()
                            .find(|t| &t.tool_use_id == tool_use_id && t.task_id.is_none())
                        {
                            task.task_id = Some(task_id.clone());
                            ids.insert(task_id, tool_use_id.clone());
                        }
                    }
                    continue;
                }
                match name.as_str() {
                    "TaskStop" | "KillBash" => {
                        if result.is_some() {
                            let task_id = field(input, &["task_id", "shell_id"]);
                            if !task_id.is_empty() {
                                if let Some(id) = ids.remove(&task_id) {
                                    close(&mut open, &id);
                                }
                            }
                        }
                        continue;
                    }
                    "TaskOutput" | "BashOutput" => {
                        let task_id = field(input, &["task_id", "shell_id"]);
                        let Some(id) = ids.get(&task_id).cloned() else {
                            continue;
                        };
                        match result {
                            None => open
                                .iter_mut()
                                .filter(|t| t.tool_use_id == id)
                                .for_each(|t| t.status = TaskStatus::Awaiting),
                            Some(r) if r.content.contains("<status>completed</status>") => {
                                close(&mut open, &id);
                                ids.remove(&task_id);
                            }
                            Some(_) => open
                                .iter_mut()
                                .filter(|t| t.tool_use_id == id)
                                .for_each(|t| t.status = TaskStatus::Running),
                        }
                        continue;
                    }
                    _ => {}
                }
                if !ids.is_empty() {
                    let read: Vec<(String, String)> = ids
                        .iter()
                        .filter(|(task_id, _)| input.contains(&format!("{task_id}.output")))
                        .map(|(t, u)| (t.clone(), u.clone()))
                        .collect();
                    for (task_id, id) in read {
                        close(&mut open, &id);
                        ids.remove(&task_id);
                    }
                }
            }
            _ => {}
        }
    }
    open
}
