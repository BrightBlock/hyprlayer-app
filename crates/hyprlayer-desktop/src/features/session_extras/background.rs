//! `BackgroundTasksIndicator.tsx` over `backgroundTask.ts`: the turn's background agents,
//! workflows and shells still running, counted beside the composer's buttons.

use std::sync::LazyLock;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, svg, Anchor, AnyElement, App, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, TimedTransformation, Transformation,
};
use gpui_component::popover::Popover;
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_ui::popover::popover;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use regex::Regex;
use serde_json::{json, Value};

use super::activity::{self, format_elapsed};
use super::now_ms;
use super::widgets::{spinner, Trigger};
use crate::features::session::model::SessionModel;
use crate::features::session::tools::{self, parse_input};

const TERMINAL: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../hyprlayer-ui/assets/icons/terminal.svg"
));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Agent,
    Workflow,
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Awaiting,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    task_id: Option<String>,
    pub tool_use_id: String,
    pub kind: Kind,
    pub label: String,
    pub status: Status,
}

fn field(input: &str, key: &str) -> String {
    parse_input(input)
        .and_then(|o| o.get(key).cloned())
        .map(|v| match v {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default()
}

fn first_line(text: &str) -> String {
    let trimmed = text.trim();
    match trimmed.split_once('\n') {
        Some((head, _)) => format!("{} …", head.trim()),
        None => trimmed.to_string(),
    }
}

/// `isBackgroundSpawn`: an Agent backgrounds unless told not to; Bash is the other way round.
pub fn is_spawn(name: &str, input: &str) -> bool {
    let background = || parse_input(input).and_then(|o| o.get("run_in_background").cloned());
    match name {
        "Workflow" => true,
        "Agent" | "Task" => background() != Some(Value::Bool(false)),
        "Bash" => background() == Some(Value::Bool(true)),
        _ => false,
    }
}

static SPAWNED: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        Regex::new(r"Command running in background with ID:\s*(\S+)\.").expect("a pattern"),
        Regex::new(r"Task ID:\s*(\S+)").expect("a pattern"),
    ]
});

fn spawned_id(content: &str) -> Option<String> {
    SPAWNED
        .iter()
        .find_map(|re| re.captures(content))
        .map(|c| c[1].to_string())
}

/// `backgroundTasksFromItems`: the tasks a turn started that no later item ended.
pub fn tasks(items: &[TranscriptItem]) -> Vec<Task> {
    let mut tasks: Vec<Task> = Vec::new();
    let drop_task = |tasks: &mut Vec<Task>, task_id: &str| {
        tasks.retain(|t| t.task_id.as_deref() != Some(task_id));
    };
    for item in items {
        match &item.kind {
            ItemKind::TaskUpdate {
                task_id,
                tool_use_id,
                status,
            } if status != "running" => match tool_use_id {
                Some(id) if tasks.iter().any(|t| &t.tool_use_id == id) => {
                    tasks.retain(|t| &t.tool_use_id != id)
                }
                _ => drop_task(&mut tasks, task_id),
            },
            ItemKind::Relaunched { .. } | ItemKind::Exit { .. } => tasks.clear(),
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result,
                parent_id: None,
                ..
            } => {
                if is_spawn(name, input) {
                    if result.as_ref().is_some_and(|r| r.is_error) {
                        continue;
                    }
                    let (description, command) =
                        (field(input, "description"), field(input, "command"));
                    let kind = tools::subagent_type(name, input);
                    let label = match (kind.is_empty(), description.is_empty()) {
                        (false, false) => format!("{kind}: {description}"),
                        (false, true) => kind,
                        (true, false) => description,
                        (true, true) => first_line(&command),
                    };
                    if !tasks.iter().any(|t| &t.tool_use_id == tool_use_id) {
                        tasks.push(Task {
                            task_id: None,
                            tool_use_id: tool_use_id.clone(),
                            kind: match name.as_str() {
                                "Bash" => Kind::Shell,
                                "Workflow" => Kind::Workflow,
                                _ => Kind::Agent,
                            },
                            label,
                            status: Status::Running,
                        });
                    }
                    let id = result
                        .as_ref()
                        .filter(|r| !r.is_error)
                        .and_then(|r| spawned_id(&r.content));
                    if let Some(task) = tasks
                        .iter_mut()
                        .find(|t| &t.tool_use_id == tool_use_id && t.task_id.is_none())
                    {
                        task.task_id = id;
                    }
                    continue;
                }
                let task_id = || {
                    let id = field(input, "task_id");
                    if id.is_empty() {
                        field(input, "shell_id")
                    } else {
                        id
                    }
                };
                match name.as_str() {
                    "TaskStop" | "KillBash" if result.is_some() => {
                        drop_task(&mut tasks, &task_id())
                    }
                    "TaskStop" | "KillBash" => {}
                    "TaskOutput" | "BashOutput" => {
                        let id = task_id();
                        match result {
                            None => tasks
                                .iter_mut()
                                .filter(|t| t.task_id.as_deref() == Some(id.as_str()))
                                .for_each(|t| t.status = Status::Awaiting),
                            Some(r) if r.content.contains("<status>completed</status>") => {
                                drop_task(&mut tasks, &id)
                            }
                            Some(_) => tasks
                                .iter_mut()
                                .filter(|t| t.task_id.as_deref() == Some(id.as_str()))
                                .for_each(|t| t.status = Status::Running),
                        }
                    }
                    _ => tasks.retain(|t| {
                        t.task_id
                            .as_ref()
                            .is_none_or(|id| !input.contains(&format!("{id}.output")))
                    }),
                }
            }
            _ => {}
        }
    }
    tasks
}

fn count_label(n: usize) -> String {
    match n {
        1 => "1 background task".into(),
        n => format!("{n} background tasks"),
    }
}

/// `animate-work-pulse`, turned by the renderer.
fn pulsing_terminal(color: gpui::Hsla) -> impl IntoElement {
    svg()
        .flex_none()
        .size(zpx(12.))
        .data(TERMINAL)
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::new(Duration::from_millis(1500))
                .from(Transformation::scale(gpui::size(0.95, 0.95)).with_alpha(0.85))
                .to(Transformation::scale(gpui::size(1.05, 1.05)).with_alpha(1.0))
                .alternate()
                .with_easing(gpui::Easing::EaseInOut)
                .with_max_fps(20.),
        )
}

fn rows(tasks: Vec<(Task, Option<f64>)>, cx: &App) -> Vec<AnyElement> {
    let t = tokens(cx);
    let now = now_ms();
    tasks
        .into_iter()
        .enumerate()
        .map(|(i, (task, at))| {
            let awaiting = task.status == Status::Awaiting;
            let id = format!("bg-task:{i}");
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .rounded(zpx(6.))
                    .px(zpx(6.))
                    .py(zpx(6.))
                    .typed(Type::Ui)
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
                    .child(spinner(t.ink_dim))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(hyprlayer_ui::fonts::MONO)
                            .text_color(t.ink)
                            .child(task.label),
                    )
                    .children(at.map(|at| {
                        div()
                            .flex_shrink_0()
                            .text_color(t.ink_dim)
                            .child(format_elapsed(now - at))
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(if awaiting { t.warn_ink } else { t.ink_dim })
                            .child(if awaiting { "waiting…" } else { "running" }),
                    ),
            )
            .into_any_element()
        })
        .collect()
}

/// The count beside the composer's goal button; its popover lists each task.
pub fn indicator(session: Option<&Entity<SessionModel>>, cx: &mut App) -> Option<AnyElement> {
    let bar = activity::bar(session?, cx)?;
    let n = bar.read(cx).tasks().len();
    if n == 0 {
        return None;
    }
    let t = tokens(cx);
    let open = bar.read(cx).tasks_open();
    let button = tracked(
        "bg-tasks",
        div()
            .id("bg-tasks")
            .relative()
            .h(zpx(24.))
            .flex()
            .items_center()
            .gap(zpx(6.))
            .rounded(zpx(4.))
            .px(zpx(6.))
            .cursor_pointer()
            .text_color(t.stages.validate)
            .when(open, |el| el.bg(t.edge.opacity(0.6)))
            .hover(move |s| s.bg(t.edge.opacity(0.6)))
            .child(pulsing_terminal(t.stages.validate))
            .child(div().typed(Type::Meta).child(n.to_string())),
    );
    let (toggle, list) = (bar.downgrade(), bar.downgrade());
    let menu: Popover = popover("bg-tasks:menu")
        .anchor(Anchor::BottomRight)
        .open(open)
        .on_open_change(move |open, _, cx| {
            let _ = toggle.update(cx, |b, cx| b.set_tasks_open(*open, cx));
        })
        .p_0()
        .trigger(Trigger(button, open))
        .content(move |_, _, cx| {
            let t = tokens(cx);
            let tasks = list
                .upgrade()
                .map(|b| b.read(cx).tasks())
                .unwrap_or_default();
            tracked(
                "bg-tasks:popover",
                div()
                    .relative()
                    // `w-72 p-1.5` inside the popover's border.
                    .w(zpx(286.))
                    .p(zpx(6.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(zpx(6.))
                            .pb(zpx(4.))
                            .pt(zpx(2.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.6))
                            .child(count_label(tasks.len())),
                    )
                    .children(rows(tasks, cx)),
            )
        });
    Some(menu.into_any_element())
}

pub fn dump(model: &Entity<SessionModel>, cx: &App) -> Value {
    let tasks = model
        .read(cx)
        .entry()
        .map(|e| tasks(&e.view.items))
        .unwrap_or_default();
    json!(tasks
        .iter()
        .map(|t| json!({
            "label": t.label,
            "kind": format!("{:?}", t.kind).to_lowercase(),
            "status": format!("{:?}", t.status).to_lowercase(),
        }))
        .collect::<Vec<_>>())
}
