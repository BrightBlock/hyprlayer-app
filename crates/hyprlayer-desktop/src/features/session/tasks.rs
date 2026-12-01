//! `planTasks.ts` and `SidebarTasksPanel`: the tasks a session tracks, read from its transcript,
//! in a panel a side column mounts with `tasks_panel`. One collapse flag serves every session.

use std::sync::LazyLock;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, ease_in_out, percentage, px, Animation, AnimationExt as _, AnyElement, App, Entity,
    FontWeight, Global, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, Transformation,
};
use hyprlayer_client::session::transcript::{ItemKind, ToolResult, TranscriptItem};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use regex::Regex;
use serde_json::{json, Map, Value};

use super::model::SessionModel;
use super::store;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    /// A status the harness named that the panel draws as pending.
    Other(String),
}

impl Status {
    fn parse(raw: &str) -> Self {
        match raw {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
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
#[derive(Default)]
struct Tracked(Vec<(String, Task)>);

impl Tracked {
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

fn ok_result(result: Option<&ToolResult>) -> Option<&str> {
    result.filter(|r| !r.is_error).map(|r| r.content.as_str())
}

/// `applyTrackingTool` with `newBatchClears`.
fn apply(
    tasks: &mut Tracked,
    name: &str,
    input: &str,
    result: Option<&ToolResult>,
    tool_use_id: &str,
) {
    let parsed: Option<Map<String, Value>> = serde_json::from_str(input).ok();
    let input = parsed.as_ref();
    match name {
        "TaskCreate" => {
            let all_done = tasks.0.iter().all(|(_, t)| t.status == Status::Completed);
            if !tasks.0.is_empty() && all_done {
                tasks.0.clear();
            }
            let id = ok_result(result)
                .and_then(|c| CREATED.captures(c))
                .map(|c| c[1].to_string());
            let key = id
                .clone()
                .unwrap_or_else(|| format!("pending:{tool_use_id}"));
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
            let listed = ok_result(result)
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

/// `planTasksFromItems`; a subagent's TodoWrite is its own list, so it is left out.
pub fn plan_tasks(items: &[TranscriptItem]) -> Vec<Task> {
    let mut tasks = Tracked::default();
    for item in items {
        if let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            parent_id,
            ..
        } = &item.kind
        {
            if !(name == "TodoWrite" && parent_id.is_some()) {
                apply(&mut tasks, name, input, result.as_ref(), tool_use_id);
            }
        }
    }
    tasks.0.into_iter().map(|(_, t)| t).collect()
}

/// `tasksCollapsed`, which the shell seeds from and saves to the host's state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Collapsed(pub bool);

impl Global for Collapsed {}

pub fn collapsed(cx: &App) -> bool {
    cx.try_global::<Collapsed>().is_some_and(|c| c.0)
}

/// `toggleTasks`, for `session.togglePlan` and the header.
pub fn toggle(cx: &mut App) {
    let next = !collapsed(cx);
    cx.set_global(Collapsed(next));
}

fn done(tasks: &[Task]) -> usize {
    tasks
        .iter()
        .filter(|t| t.status == Status::Completed)
        .count()
}

/// The panel's state for the drive bridge and the E2E.
pub fn dump(session: &Entity<SessionModel>, cx: &App) -> Value {
    let tasks = session
        .read(cx)
        .entry()
        .map(|e| plan_tasks(&e.view.items))
        .unwrap_or_default();
    json!({
        "tasks": tasks.iter().map(|t| json!({ "id": t.id, "subject": t.subject, "status": t.status.as_str() })).collect::<Vec<_>>(),
        "tasksDone": format!("{}/{}", done(&tasks), tasks.len()),
        "tasksCollapsed": collapsed(cx),
    })
}

/// `StatusGlyph`: a spinner or an accent square in progress, a check done, else an empty box.
fn glyph(status: &Status, working: bool, cx: &App) -> AnyElement {
    let t = tokens(cx);
    match status {
        Status::InProgress if working => tracked(
            "tasks:spinner",
            div().relative().flex().child(
                icon(Key::Loading, Size::Xs)
                    .text_color(t.ink_dim)
                    .with_animation(
                        "tasks:spin",
                        Animation::new(Duration::from_secs(1)).repeat(),
                        |i, delta| i.transform(Transformation::rotate(percentage(delta))),
                    ),
            ),
        )
        .into_any_element(),
        Status::InProgress => div()
            .size(zpx(10.))
            .rounded(zpx(3.))
            .bg(t.accent)
            .into_any_element(),
        Status::Completed => icon(Key::Check, Size::Xs)
            .text_color(t.ok)
            .into_any_element(),
        Status::Pending | Status::Other(_) => div()
            .size(zpx(12.))
            .rounded(zpx(3.))
            .border_1()
            .border_color(t.ink_dim.opacity(0.5))
            .into_any_element(),
    }
}

/// `SidebarTasksPanel` for `session`; `None` while it tracks no tasks. The column that mounts
/// it gives it room: open, it grows to fill; folded, it keeps its header's height.
pub fn tasks_panel(session: &Entity<SessionModel>, cx: &App) -> Option<AnyElement> {
    let entry = session.read(cx).entry()?;
    let tasks = plan_tasks(&entry.view.items);
    if tasks.is_empty() {
        return None;
    }
    let working = store::is_working(&entry.view);
    let open = !collapsed(cx);
    let t = tokens(cx);
    let active = tasks.iter().any(|t| t.status == Status::InProgress);
    let mark = icon(Key::Tasks, Size::Sm);
    let mark = match active && working {
        true => mark
            .with_animation(
                "tasks:pulse",
                Animation::new(Duration::from_millis(1500)).repeat(),
                // `work-pulse`: 0.95→1.05→0.95 scale, 0.85→1→0.85 opacity, eased each half.
                move |i, delta| {
                    let wave = ease_in_out(1. - (2. * delta - 1.).abs());
                    i.transform(Transformation::scale(gpui::size(
                        0.95 + 0.1 * wave,
                        0.95 + 0.1 * wave,
                    )))
                    .opacity(0.85 + 0.15 * wave)
                },
            )
            .into_any_element(),
        false => mark.into_any_element(),
    };
    let header = div()
        .id("tasks:header")
        .relative()
        .h(zpx(36.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(12.))
        .cursor_pointer()
        .text_color(t.ink_dim)
        .hover(move |s| s.text_color(t.ink))
        .on_click(|_, _, cx| toggle(cx))
        .child(
            div()
                .w(zpx(12.))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .child(icon(
                    if open {
                        Key::ChevronDown
                    } else {
                        Key::ChevronRight
                    },
                    Size::Xs,
                )),
        )
        .child(mark)
        .child(div().typed(Type::Label).child("Tasks"))
        .child(div().ml_auto().typed(Type::Meta).child(format!(
            "{}/{}",
            done(&tasks),
            tasks.len()
        )));
    let rows = tasks.iter().enumerate().map(|(i, task)| {
        let subject = div()
            .flex_1()
            .min_w_0()
            .child(task.subject.clone())
            .map(|el| match task.status {
                Status::Completed => {
                    let mut el = el.text_color(t.ink_dim);
                    el.text_style().strikethrough = Some(StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(t.ink_dim.opacity(0.4)),
                    });
                    el
                }
                Status::InProgress => el.text_color(t.ink).font_weight(FontWeight::MEDIUM),
                Status::Pending | Status::Other(_) => el.text_color(t.ink_dim),
            });
        tracked(
            format!("tasks:row:{i}"),
            div()
                .relative()
                .flex()
                .items_start()
                .gap(zpx(8.))
                .px(zpx(6.))
                .py(zpx(4.))
                .typed(Type::Ui)
                .child(
                    div()
                        .mt(zpx(2.))
                        .size(zpx(12.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(glyph(&task.status, working, cx)),
                )
                .child(subject),
        )
    });
    let list = open.then(|| {
        div()
            .id("tasks:list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .border_t_1()
            .border_color(t.edge)
            .px(zpx(6.))
            .py(zpx(4.))
            .children(rows)
    });
    let panel = div()
        .relative()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(t.edge)
        .map(|el| match open {
            true => el.flex_1().min_h_0(),
            false => el.flex_shrink_0(),
        })
        .child(tracked("tasks:header", header))
        .when_some(list, |el, list| el.child(list));
    Some(tracked("tasks:panel", panel).into_any_element())
}
