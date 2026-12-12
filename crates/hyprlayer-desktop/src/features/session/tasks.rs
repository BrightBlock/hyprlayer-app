//! `planTasks.ts` and `SidebarTasksPanel`: the tasks a session tracks, read from its transcript,
//! in a panel a side column mounts with `tasks_panel`. One collapse flag serves every session.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Entity, FontWeight, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, StrikethroughStyle, Styled as _,
};
use hyprlayer_client::session::transcript::{ItemKind, ToolResult, TranscriptItem};
use hyprlayer_core::task_list;
use hyprlayer_ui::icon::{icon, spinner, work_pulse, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::model::SessionModel;
use super::store;

pub use hyprlayer_core::task_list::{Status, Task, Tracked};

fn ok_result(result: Option<&ToolResult>) -> Option<&str> {
    result.filter(|r| !r.is_error).map(|r| r.content.as_str())
}

/// `applyTrackingTool` over a transcript item, which holds its result.
pub(crate) fn apply(
    tasks: &mut Tracked,
    name: &str,
    input: &str,
    result: Option<&ToolResult>,
    tool_use_id: &str,
    clears: bool,
) {
    task_list::apply(tasks, name, input, ok_result(result), tool_use_id, clears);
}

/// `planTasksFromItems`; a subagent's TodoWrite is its own list, so it is left out. A TaskCreate
/// whose result failed, or whose turn ended without one, made no task, as core's fold reads it.
pub fn plan_tasks(items: &[TranscriptItem], working: bool) -> Vec<Task> {
    let last_end = items
        .iter()
        .rposition(|i| matches!(i.kind, ItemKind::Interrupted | ItemKind::Exit { .. }));
    let mut tasks = Tracked::default();
    for (at, item) in items.iter().enumerate() {
        if let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            parent_id,
            ..
        } = &item.kind
        {
            let turn_over = !working || last_end.is_some_and(|end| at < end);
            let made_nothing =
                name == "TaskCreate" && result.as_ref().map_or(turn_over, |r| r.is_error);
            if !made_nothing && !task_list::is_subagent_todo(name, parent_id.as_deref()) {
                apply(&mut tasks, name, input, result.as_ref(), tool_use_id, true);
            }
        }
    }
    tasks.into_tasks()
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
    tasks.iter().filter(|t| t.status.is_closed()).count()
}

/// The panel's state for the drive bridge and the E2E.
pub fn dump(session: &Entity<SessionModel>, cx: &App) -> Value {
    let tasks = session
        .read(cx)
        .entry()
        .map(|e| plan_tasks(&e.view.items, store::is_working(&e.view)))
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
            div().relative().flex().child(spinner(Size::Xs, t.ink_dim)),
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
        Status::Pending | Status::Cancelled | Status::Other(_) => div()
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
    let working = store::is_working(&entry.view);
    let tasks = plan_tasks(&entry.view.items, working);
    if tasks.is_empty() {
        return None;
    }
    let open = !collapsed(cx);
    let t = tokens(cx);
    let active = tasks.iter().any(|t| t.status == Status::InProgress);
    let mark = match active && working {
        true => work_pulse(Key::Tasks, Size::Sm, None).into_any_element(),
        false => icon(Key::Tasks, Size::Sm).into_any_element(),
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
        .child(div().typed(Type::Label).child("TASKS"))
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
                Status::Completed | Status::Cancelled => {
                    let mut el = el.text_color(t.ink_dim);
                    el.text_style().strikethrough = Some(StrikethroughStyle {
                        thickness: gpui::px(1.),
                        color: Some(t.ink_dim.opacity(0.4)),
                    });
                    el
                }
                Status::InProgress => el.text_color(t.ink).font_weight(FontWeight::MEDIUM),
                Status::Pending | Status::Other(_) => el.text_color(t.ink_dim),
            });
        tracked_with(
            || format!("tasks:row:{i}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use hyprlayer_client::session::transcript::ToolResult;

    fn create(id: &str, subject: &str, result: Option<(&str, bool)>) -> TranscriptItem {
        TranscriptItem {
            id: format!("i-{id}"),
            seq: None,
            kind: ItemKind::Tool {
                tool_use_id: id.into(),
                name: "TaskCreate".into(),
                input: format!(r#"{{"subject":"{subject}"}}"#),
                result: result.map(|(content, is_error)| ToolResult {
                    content: content.into(),
                    is_error,
                }),
                parent_id: None,
                skill_body: None,
            },
        }
    }

    fn subjects(items: &[TranscriptItem], working: bool) -> Vec<String> {
        plan_tasks(items, working)
            .into_iter()
            .map(|t| t.subject)
            .collect()
    }

    #[test]
    fn a_task_create_that_failed_or_lost_its_turn_shows_no_task() {
        let made = create("c1", "a", Some(("Task #1 created successfully", false)));
        let failed = create("c2", "b", Some(("[Request interrupted by user]", true)));
        let running = create("c3", "c", None);
        assert_eq!(subjects(&[made.clone(), failed.clone()], false), ["a"]);
        assert_eq!(
            subjects(&[made.clone(), running.clone()], true),
            ["a", "c"],
            "a create still running counts"
        );
        assert_eq!(subjects(&[made.clone(), running.clone()], false), ["a"]);
        let interrupted = TranscriptItem {
            id: "i-int".into(),
            seq: None,
            kind: ItemKind::Interrupted,
        };
        assert_eq!(
            subjects(&[made, running, interrupted], true),
            ["a"],
            "an earlier turn's create that never answered"
        );
    }
}
