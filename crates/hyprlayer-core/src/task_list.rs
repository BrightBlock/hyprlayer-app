//! `planTasks.ts`: the task list an agent keeps through its TodoWrite and Task* tools. The desktop
//! folds it over a transcript's items; a session's actor folds it over events as they pass.

use std::collections::HashMap;
use std::sync::LazyLock;

use hyprlayer_models::{SessionEvent, TaskProgress};
use regex::Regex;
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    /// opencode's dropped item: drawn struck, with no check.
    Cancelled,
    /// A status the harness named that the panel draws as pending.
    Other(String),
}

impl Status {
    fn parse(raw: &str) -> Self {
        match raw {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            other => Self::Other(other.to_string()),
        }
    }

    /// Nothing is left to do for it: it counts as done, on every surface and for every harness.
    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Other(raw) => raw,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The harness's id; `None` for a TaskCreate whose result named none.
    pub id: Option<String>,
    pub subject: String,
    pub status: Status,
}

/// A JS `Map`'s order: setting a key keeps its place, a new or deleted-then-set one goes last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracked(Vec<(String, Task)>);

impl Tracked {
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Task)> {
        self.0.iter().map(|(k, t)| (k.as_str(), t))
    }

    pub fn into_tasks(self) -> Vec<Task> {
        self.0.into_iter().map(|(_, t)| t).collect()
    }

    /// `None` while it tracks no tasks.
    pub fn progress(&self) -> Option<TaskProgress> {
        let done = self.0.iter().filter(|(_, t)| t.status.is_closed()).count();
        let active = (self.0.iter())
            .find(|(_, t)| t.status == Status::InProgress)
            .map(|(_, t)| t.subject.clone());
        (!self.0.is_empty()).then_some(TaskProgress {
            done: done as u32,
            total: self.0.len() as u32,
            active,
        })
    }

    fn get(&self, key: &str) -> Option<&Task> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, t)| t)
    }

    fn set(&mut self, key: String, task: Task) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some((_, slot)) => *slot = task,
            None => self.0.push((key, task)),
        }
    }

    fn delete(&mut self, key: &str) {
        self.0.retain(|(k, _)| k != key);
    }

    /// The subject and status a re-set keeps when the call names none.
    fn kept(&self, key: &str) -> (String, Status) {
        self.get(key).map_or_else(
            || (String::new(), Status::Pending),
            |t| (t.subject.clone(), t.status.clone()),
        )
    }
}

static CREATED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Task #(\d+)\b").expect("a valid pattern"));
static LISTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#(\d+)\s+\[([^\]]+)\]\s+(.*)$").expect("a valid pattern"));

/// `str`: a string as is, a number or a bool as its text, anything else empty.
fn text(input: Option<&Map<String, Value>>, key: &str) -> String {
    match input.and_then(|i| i.get(key)) {
        Some(Value::String(s)) => s.clone(),
        Some(v @ (Value::Number(_) | Value::Bool(_))) => v.to_string(),
        _ => String::new(),
    }
}

fn or(first: String, then: impl FnOnce() -> String) -> String {
    if first.is_empty() {
        then()
    } else {
        first
    }
}

/// A subagent's TodoWrite is its own list, not the session's.
pub fn is_subagent_todo(name: &str, parent_id: Option<&str>) -> bool {
    name == "TodoWrite" && parent_id.is_some()
}

/// `applyTrackingTool`; `ok` is the call's result unless it failed, and `clears` is its
/// `newBatchClears`.
pub fn apply(
    tasks: &mut Tracked,
    name: &str,
    input: &str,
    ok: Option<&str>,
    tool_use_id: &str,
    clears: bool,
) {
    match name {
        "TaskCreate" => {
            let parsed: Option<Map<String, Value>> = serde_json::from_str(input).ok();
            let input = parsed.as_ref();
            let all_done = tasks.0.iter().all(|(_, t)| t.status.is_closed());
            if clears && !tasks.0.is_empty() && all_done {
                tasks.0.clear();
            }
            let id = ok
                .and_then(|c| CREATED.captures(c))
                .map(|c| c[1].to_string());
            let key = id.clone().unwrap_or_else(|| pending_key(tool_use_id));
            let (subject, status) = tasks.kept(&key);
            let subject = or(text(input, "subject"), || subject);
            tasks.set(
                key,
                Task {
                    id,
                    subject,
                    status,
                },
            );
        }
        "TaskUpdate" => {
            let parsed: Option<Map<String, Value>> = serde_json::from_str(input).ok();
            let input = parsed.as_ref();
            let id = text(input, "taskId");
            if id.is_empty() {
                return;
            }
            let status = text(input, "status");
            if status == "deleted" {
                return tasks.delete(&id);
            }
            let (subject, kept) = tasks.kept(&id);
            let task = Task {
                id: Some(id.clone()),
                subject: or(text(input, "subject"), || subject),
                status: match status.as_str() {
                    "" => kept,
                    s => Status::parse(s),
                },
            };
            tasks.set(id, task);
        }
        "TaskList" => {
            let listed = ok
                .into_iter()
                .flat_map(str::lines)
                .filter_map(|line| LISTED.captures(line.trim()))
                .map(|m| {
                    (
                        m[1].to_string(),
                        m[3].trim().to_string(),
                        Status::parse(m[2].trim()),
                    )
                })
                .collect::<Vec<_>>();
            for (id, subject, status) in listed {
                let subject = or(subject, || tasks.kept(&id).0);
                tasks.set(
                    id.clone(),
                    Task {
                        id: Some(id),
                        subject,
                        status,
                    },
                );
            }
        }
        "TodoWrite" => {
            let parsed: Option<Map<String, Value>> = serde_json::from_str(input).ok();
            let input = parsed.as_ref();
            tasks.0.clear();
            let todos = input.and_then(|i| i.get("todos")).and_then(Value::as_array);
            for (i, todo) in todos.into_iter().flatten().enumerate() {
                let todo = todo.as_object();
                let id = (i + 1).to_string();
                let task = Task {
                    id: Some(id.clone()),
                    subject: or(text(todo, "content"), || text(todo, "activeForm")),
                    status: Status::parse(&or(text(todo, "status"), || "pending".into())),
                };
                tasks.set(id, task);
            }
        }
        _ => {}
    }
}

fn pending_key(tool_use_id: &str) -> String {
    format!("pending:{tool_use_id}")
}

/// The list folded over a session's events as they arrive. A transcript item holds its result,
/// but an event stream sends it later, so a call whose result matters waits for it here.
#[derive(Clone, Debug, Default)]
pub struct EventFold {
    tasks: Tracked,
    awaiting: HashMap<String, (String, String)>,
}

impl EventFold {
    pub fn tasks(&self) -> &Tracked {
        &self.tasks
    }

    /// Whether a call still waits on its result, so a reader knows results are worth parsing.
    pub fn awaiting(&self) -> bool {
        !self.awaiting.is_empty()
    }

    /// True when the event changed the list.
    pub fn apply(&mut self, event: &SessionEvent) -> bool {
        let before = self.tasks.clone();
        match event {
            SessionEvent::ToolUse {
                id,
                name,
                input,
                parent_id,
            } if !is_subagent_todo(name, parent_id.as_deref()) => match name.as_str() {
                "TaskCreate" | "TaskList" => {
                    apply(&mut self.tasks, name, input, None, id, true);
                    self.awaiting
                        .insert(id.clone(), (name.clone(), input.clone()));
                }
                _ => apply(&mut self.tasks, name, input, None, id, true),
            },
            SessionEvent::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => {
                if let Some((name, input)) = self.awaiting.remove(tool_use_id) {
                    let ok = (!is_error).then_some(content.as_str());
                    match (name.as_str(), ok) {
                        // A failed create made no task; a created one is keyed by its own id.
                        ("TaskCreate", None) => self.tasks.delete(&pending_key(tool_use_id)),
                        ("TaskCreate", Some(_)) => {
                            self.tasks.delete(&pending_key(tool_use_id));
                            apply(&mut self.tasks, &name, &input, ok, tool_use_id, false);
                        }
                        _ => apply(&mut self.tasks, &name, &input, ok, tool_use_id, false),
                    }
                }
            }
            SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. } => self.end_turn(),
            _ => {}
        }
        self.tasks != before
    }

    /// The turn is over, so a call still waiting on its result never gets one: a create whose
    /// result never came made no task.
    pub fn end_turn(&mut self) {
        for (id, (name, _)) in self.awaiting.drain() {
            if name == "TaskCreate" {
                self.tasks.delete(&pending_key(&id));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_use(id: &str, name: &str, input: &str, parent: Option<&str>) -> SessionEvent {
        SessionEvent::ToolUse {
            id: id.into(),
            name: name.into(),
            input: input.into(),
            parent_id: parent.map(str::to_string),
        }
    }

    fn result(id: &str, content: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            tool_use_id: id.into(),
            content: content.into(),
            is_error: false,
            parent_id: None,
        }
    }

    fn progress(fold: &EventFold) -> Option<(u32, u32)> {
        fold.tasks().progress().map(|p| (p.done, p.total))
    }

    fn active(fold: &EventFold) -> Option<String> {
        fold.tasks().progress().and_then(|p| p.active)
    }

    #[test]
    fn todo_write_replaces_the_list_and_a_subagents_is_left_out() {
        let mut fold = EventFold::default();
        assert_eq!(progress(&fold), None);
        let todos = r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"in_progress"},{"content":"c","status":"pending"},{"content":"d","status":"pending"}]}"#;
        assert!(fold.apply(&tool_use("t1", "TodoWrite", todos, None)));
        assert_eq!(progress(&fold), Some((1, 4)));
        assert_eq!(active(&fold).as_deref(), Some("b"));
        let sub = r#"{"todos":[{"content":"x","status":"completed"}]}"#;
        assert!(!fold.apply(&tool_use("t2", "TodoWrite", sub, Some("agent-1"))));
        assert_eq!(progress(&fold), Some((1, 4)));
        assert!(
            !fold.apply(&result("t1", "ok")),
            "a TodoWrite's result changes nothing"
        );
    }

    #[test]
    fn task_create_takes_its_id_from_the_result_and_counts_once() {
        let mut fold = EventFold::default();
        fold.apply(&tool_use("c1", "TaskCreate", r#"{"subject":"lint"}"#, None));
        assert_eq!(progress(&fold), Some((0, 1)));
        fold.apply(&result("c1", "Task #3 created successfully"));
        assert_eq!(progress(&fold), Some((0, 1)));
        let names: Vec<&str> = fold.tasks().entries().map(|(k, _)| k).collect();
        assert_eq!(names, ["3"]);
        fold.apply(&tool_use(
            "u1",
            "TaskUpdate",
            r#"{"taskId":"3","status":"completed"}"#,
            None,
        ));
        assert_eq!(progress(&fold), Some((1, 1)));
        fold.apply(&tool_use(
            "u2",
            "TaskUpdate",
            r#"{"taskId":"3","status":"deleted"}"#,
            None,
        ));
        assert_eq!(progress(&fold), None);
    }

    /// opencode's todowrite marks a dropped item `cancelled`: nothing is left to do for it.
    #[test]
    fn a_cancelled_task_counts_as_closed() {
        let mut fold = EventFold::default();
        let todos = r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"cancelled"},{"content":"c","status":"in_progress"}]}"#;
        fold.apply(&tool_use("t1", "TodoWrite", todos, None));
        assert_eq!(progress(&fold), Some((2, 3)));
        let statuses: Vec<&str> = fold
            .tasks()
            .entries()
            .map(|(_, t)| t.status.as_str())
            .collect();
        assert_eq!(statuses, ["completed", "cancelled", "in_progress"]);
    }

    #[test]
    fn a_new_batch_clears_a_list_left_completed_or_cancelled() {
        let mut fold = EventFold::default();
        fold.apply(&tool_use("c1", "TaskCreate", r#"{"subject":"a"}"#, None));
        fold.apply(&result("c1", "Task #1 created successfully"));
        fold.apply(&tool_use(
            "u1",
            "TaskUpdate",
            r#"{"taskId":"1","status":"cancelled"}"#,
            None,
        ));
        fold.apply(&tool_use("c2", "TaskCreate", r#"{"subject":"b"}"#, None));
        assert_eq!(
            progress(&fold),
            Some((0, 1)),
            "a cancelled batch is closed, so a new one clears it"
        );
    }

    #[test]
    fn a_task_create_that_failed_created_nothing() {
        let mut fold = EventFold::default();
        fold.apply(&tool_use("c1", "TaskCreate", r#"{"subject":"lint"}"#, None));
        fold.apply(&SessionEvent::ToolResult {
            tool_use_id: "c1".into(),
            content: "[Request interrupted by user for tool use]".into(),
            is_error: true,
            parent_id: None,
        });
        assert_eq!(progress(&fold), None);
    }

    #[test]
    fn a_turn_that_ends_before_a_task_creates_result_drops_it() {
        let mut fold = EventFold::default();
        fold.apply(&tool_use("c1", "TaskCreate", r#"{"subject":"a"}"#, None));
        fold.apply(&result("c1", "Task #1 created successfully"));
        fold.apply(&tool_use("c2", "TaskCreate", r#"{"subject":"b"}"#, None));
        assert_eq!(progress(&fold), Some((0, 2)));
        assert!(fold.apply(&SessionEvent::TurnDone {
            cost_usd: None,
            num_turns: None,
            context_tokens: None,
            turn_status: None,
            thread_tokens: None,
        }));
        assert_eq!(progress(&fold), Some((0, 1)), "c2's task is a phantom");
        assert!(!fold.awaiting());
        assert!(!fold.apply(&result("c2", "Task #2 created successfully")));
    }

    #[test]
    fn task_list_reads_its_result() {
        let mut fold = EventFold::default();
        assert!(!fold.apply(&tool_use("l1", "TaskList", "{}", None)));
        assert!(fold.apply(&result("l1", "#1 [completed] build\n#2 [in_progress] test")));
        assert_eq!(progress(&fold), Some((1, 2)));
    }
}
