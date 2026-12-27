//! `PlanCoverage`: the review's Plan tab, each phase's tasks with the files they changed and its
//! success criteria.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};
use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_ui::cursor;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ReviewTab;
use super::attribution::{Attribution, tasks_for_file};
use super::model::basename;
use super::slots::act;
use crate::plan_doc::{CheckGroup, PlanDoc, RowKind};

pub struct Chip {
    pub path: String,
    pub viewed: bool,
}

/// A task's or a phase's chips; `group` keys them, as `task:<key>` or `phase:<label>`.
pub struct Files {
    pub group: String,
    pub chips: Vec<Chip>,
}

pub struct Task {
    pub title: String,
    pub files: Files,
}

pub struct Criterion {
    pub key: String,
    pub title: String,
    pub checked: bool,
}

pub struct Group {
    pub label: &'static str,
    pub rows: Vec<Criterion>,
}

pub struct PhaseCard {
    pub label: String,
    pub name: String,
    /// Phase-level work, shown when there is some or the phase has no tasks.
    pub files: Option<Files>,
    pub tasks: Vec<Task>,
    pub criteria: Vec<Group>,
}

impl PhaseCard {
    pub fn title(&self) -> String {
        match self.name.is_empty() {
            true => format!("Phase {}", self.label),
            false => format!("Phase {} · {}", self.label, self.name),
        }
    }
}

/// `localeCompare` near enough for paths: case folds first.
fn locale(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn check_label(group: Option<CheckGroup>) -> &'static str {
    match group {
        Some(CheckGroup::Automated) => "Automated",
        Some(CheckGroup::Manual) => "Manual",
        None => "Checks",
    }
}

/// `criteriaGroups`: consecutive rows of one label share a group.
fn groups(rows: impl Iterator<Item = (Option<CheckGroup>, Criterion)>) -> Vec<Group> {
    rows.fold(Vec::new(), |mut out: Vec<Group>, (group, row)| {
        let label = check_label(group);
        match out.last_mut().filter(|g| g.label == label) {
            Some(last) => last.rows.push(row),
            None => out.push(Group {
                label,
                rows: vec![row],
            }),
        }
        out
    })
}

pub fn coverage(
    doc: &PlanDoc,
    files: &[ReviewFile],
    a: &Attribution,
    viewed: &HashSet<&str>,
) -> Vec<PhaseCard> {
    // `filesByTask`: a doc row by key, phase-level work by phase label.
    let by_task = files
        .iter()
        .fold(HashMap::<String, Vec<&ReviewFile>>::new(), |mut out, f| {
            for r in tasks_for_file(a, &f.path, f.old_path.as_deref()) {
                let Some(phase) = &r.phase else { continue };
                let key = match &r.task {
                    Some(task) => format!("task:{task}"),
                    None => format!("phase:{phase}"),
                };
                let list = out.entry(key).or_default();
                if !list.iter().any(|g| g.path == f.path) {
                    list.push(f);
                }
            }
            out
        });
    let chips = |group: String| -> Option<Files> {
        let mut chips: Vec<Chip> = by_task
            .get(&group)?
            .iter()
            .map(|f| Chip {
                path: f.path.clone(),
                viewed: viewed.contains(f.path.as_str()),
            })
            .collect();
        chips.sort_by(|a, b| locale(&a.path, &b.path));
        Some(Files { group, chips })
    };
    let files_or_none = |group: String| {
        chips(group.clone()).unwrap_or(Files {
            group,
            chips: Vec::new(),
        })
    };
    doc.phases
        .iter()
        .map(|p| {
            let tasks: Vec<Task> = p
                .rows
                .iter()
                .filter(|r| r.kind == RowKind::Task)
                .map(|r| Task {
                    title: r.title.clone(),
                    files: files_or_none(format!("task:{}", r.key)),
                })
                .collect();
            let phase_group = format!("phase:{}", p.label);
            let files = match tasks.is_empty() {
                true => Some(files_or_none(phase_group)),
                false => chips(phase_group),
            };
            let criteria = groups(p.rows.iter().filter_map(|r| match r.kind {
                RowKind::Check(group) => Some((
                    group,
                    Criterion {
                        key: r.key.clone(),
                        title: r.title.clone(),
                        checked: r.checked,
                    },
                )),
                RowKind::Task => None,
            }));
            PhaseCard {
                label: p.label.clone(),
                name: p.name.clone(),
                files,
                tasks,
                criteria,
            }
        })
        .collect()
}

fn files_json(f: &Files) -> Value {
    json!(
        f.chips
            .iter()
            .map(|c| json!({ "path": c.path, "viewed": c.viewed }))
            .collect::<Vec<_>>()
    )
}

pub fn dump(cards: &[PhaseCard]) -> Value {
    json!({
        "phases": cards.iter().map(|p| json!({
            "label": p.label,
            "title": p.title(),
            "files": p.files.as_ref().map(files_json),
            "tasks": p.tasks.iter().map(|t| json!({ "title": t.title, "files": files_json(&t.files) })).collect::<Vec<_>>(),
            "criteria": p.criteria.iter().map(|g| json!({
                "label": g.label,
                "rows": g.rows.iter().map(|r| json!({ "title": r.title, "checked": r.checked })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// `FileChips`: a chip selects its file in Files.
fn chips(files: &Files, paint: &Paint, t: &Tokens) -> AnyElement {
    if files.chips.is_empty() {
        return tracked_with(
            || format!("review-plan-empty:{}", files.group),
            div()
                .relative()
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child("No code changes for this task."),
        )
        .into_any_element();
    }
    let edge = t.edge;
    div()
        .flex()
        .flex_wrap()
        .gap(zpx(6.))
        .children(files.chips.iter().map(|c| {
            let id = format!("review-plan-chip:{}:{}", files.group, c.path);
            let path = c.path.clone();
            let here = paint
                .cursor
                .at
                .as_ref()
                .is_some_and(|(group, path)| *group == files.group && *path == c.path);
            let mark = c.viewed.then(|| {
                tracked_with(
                    || format!("{id}:viewed"),
                    div()
                        .relative()
                        .flex_none()
                        .text_color(t.ok)
                        .child(icon(Key::Check, Size::Xs)),
                )
            });
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .max_w_full()
                    .h(zpx(24.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .px(zpx(8.))
                    .rounded(zpx(4.))
                    .border_1()
                    .border_color(edge)
                    .when(here, |d| {
                        d.bg(t.cursor.wash)
                            .child(
                                cursor::bar(paint.cursor.bright, t)
                                    .top(zpx(4.))
                                    .bottom(zpx(4.))
                                    .rounded(zpx(2.)),
                            )
                            .child(paint.tab.chaser(paint.weak))
                    })
                    .typed(Type::Meta)
                    .text_color(if c.viewed { t.ink_4 } else { t.ink_2 })
                    .cursor_pointer()
                    .hover(move |s| s.bg(edge.opacity(0.7)))
                    .children(mark)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(basename(&c.path).to_string()),
                    )
                    .on_click(act(paint.weak, move |tab, _, cx| {
                        tab.select_from_plan(&path, cx)
                    })),
            )
        }))
        .into_any_element()
}

fn checkbox(checked: bool, t: &Tokens) -> impl IntoElement {
    div()
        .flex_none()
        .mt(zpx(2.))
        .size(zpx(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(3.))
        .border_1()
        .opacity(0.5)
        .map(|el| match checked {
            true => el
                .border_color(t.accent)
                .bg(t.accent)
                .text_color(t.accent_ink)
                .child(icon(Key::Check, Size::Xs)),
            false => el.border_color(t.ink_dim),
        })
}

fn phase_card(p: &PhaseCard, paint: &Paint, t: &Tokens) -> AnyElement {
    let tasks = (!p.tasks.is_empty()).then(|| {
        let count = p.tasks.len();
        div()
            .flex()
            .flex_col()
            .children(p.tasks.iter().enumerate().map(|(i, task)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(8.))
                    .when(i > 0, |d| {
                        d.pt(zpx(12.))
                            .border_t_1()
                            .border_color(t.edge.opacity(0.6))
                    })
                    .when(i + 1 < count, |d| d.pb(zpx(12.)))
                    .child(
                        tracked_with(
                            || format!("review-plan-{}", task.files.group),
                            div().relative(),
                        )
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(task.title.clone()),
                    )
                    .child(chips(&task.files, paint, t))
            }))
    });
    let criteria = (!p.criteria.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .pt(zpx(12.))
            .border_t_1()
            .border_color(t.edge)
            // `text-label` uppercases in the webview.
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("SUCCESS CRITERIA"),
            )
            .children(p.criteria.iter().map(|g| {
                div()
                    .child(
                        div()
                            .mb(zpx(8.))
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(g.label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(zpx(6.))
                            .children(g.rows.iter().map(|row| {
                                tracked_with(
                                    || format!("review-plan-criterion:{}", row.key),
                                    div().relative(),
                                )
                                .flex()
                                .items_start()
                                .gap(zpx(8.))
                                .typed(Type::Ui)
                                .text_color(t.ink_2)
                                .child(checkbox(row.checked, t))
                                .child(
                                    div()
                                        .min_w_0()
                                        .when(row.checked, |d| d.text_color(t.ink_4))
                                        .child(row.title.clone()),
                                )
                            })),
                    )
            }))
    });
    tracked_with(
        || format!("review-plan-phase:{}", p.label),
        div().relative(),
    )
    .flex()
    .flex_col()
    .gap(zpx(16.))
    .rounded(zpx(5.))
    .border_1()
    .border_color(t.edge)
    .bg(t.panel)
    .p(zpx(16.))
    .child(
        div()
            .flex()
            .typed(Type::Ui)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.ink)
            .child(format!("Phase {}", p.label))
            .when(!p.name.is_empty(), |d| {
                d.child(
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.ink_dim)
                        .child(format!(" · {}", p.name)),
                )
            }),
    )
    .children(p.files.as_ref().map(|f| chips(f, paint, t)))
    .children(tasks)
    .children(criteria)
    .into_any_element()
}

pub struct ChipCursor {
    pub at: Option<(String, String)>,
    pub bright: bool,
}

struct Paint<'a> {
    cursor: &'a ChipCursor,
    tab: &'a ReviewTab,
    weak: &'a WeakEntity<ReviewTab>,
}

pub fn render(
    cards: &[PhaseCard],
    cursor: &ChipCursor,
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let paint = Paint { cursor, tab, weak };
    tracked(
        "review-plan",
        div()
            .id("review-plan")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&tab.keys.plan_scroll),
    )
    .child(
        div()
            .mx_auto()
            .max_w(zpx(880.))
            .flex()
            .flex_col()
            .gap(zpx(16.))
            .px(zpx(32.))
            .pb(zpx(40.))
            .pt(zpx(24.))
            .child(
                div()
                    .typed(Type::H3)
                    .text_color(t.ink)
                    .child("Plan coverage"),
            )
            .children(cards.iter().map(|p| phase_card(p, &paint, &t))),
    )
    .into_any_element()
}
