//! The `components/ui.tsx` pieces only the skill views draw: StepList/StepRow, Spinner and the
//! preview's file rows.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, SharedString,
    Styled as _,
};
use hyprlayer_models::StepStatus;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub fn step_list(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let t = tokens(cx);
    let mut list = div()
        .flex()
        .flex_col()
        .rounded(px(6.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2.opacity(0.4));
    for (i, row) in rows.into_iter().enumerate() {
        list = list.child(
            div()
                .when(i > 0, |el| {
                    el.border_t_1().border_color(t.edge.opacity(0.6))
                })
                .child(row),
        );
    }
    list
}

/// `StepRow`: a failed or skipped step says so in place of its detail.
pub fn step_row(
    label: impl Into<SharedString>,
    status: Option<StepStatus>,
    detail: Option<String>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let shown = match status {
        Some(StepStatus::Failed) => Some("failed".to_string()),
        Some(StepStatus::Skipped) => Some("skipped".to_string()),
        _ => detail,
    };
    let mark = match status {
        Some(StepStatus::Done) => div().text_color(t.ok).child(icon(Key::Check, Size::Sm)),
        Some(StepStatus::Running) => div()
            .text_color(t.ink_dim)
            .child(icon(Key::Loading, Size::Sm)),
        Some(StepStatus::Failed) => div()
            .text_color(t.bad_ink)
            .child(icon(Key::Close, Size::Xs)),
        _ => div().size(px(5.0)).rounded_full().bg(t.edge),
    };
    let loud = matches!(status, Some(StepStatus::Running | StepStatus::Failed));
    let faint = matches!(status, None | Some(StepStatus::Skipped));
    div()
        .h(px(36.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(12.0))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Body)
                .text_color(if loud { t.ink } else { t.ink_dim })
                .when(faint, |el| el.opacity(0.6))
                .child(label.into()),
        )
        .children(shown.map(|s| {
            let failed = status == Some(StepStatus::Failed);
            let skipped = status == Some(StepStatus::Skipped);
            div()
                .flex_none()
                .max_w(px(190.0))
                .truncate()
                .typed(if skipped { Type::Ui } else { Type::Meta })
                .text_color(if failed { t.bad } else { t.ink_dim })
                .when(skipped, |el| el.opacity(0.6))
                .child(s)
        }))
        .into_any_element()
}

pub fn spinner(cx: &App) -> Div {
    div()
        .h(px(96.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(tokens(cx).ink_dim)
        .child(icon(Key::Loading, Size::Md))
}

/// The dashed box a list shows when nothing matches.
pub fn empty_note(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .mx(px(2.0))
        .rounded(px(6.0))
        .border_1()
        .border_dashed()
        .border_color(t.edge)
        .px(px(10.0))
        .py(px(10.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(text.into())
}

pub fn dim_label(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .text_color(tokens(cx).ink_dim)
        .child(text.into())
}

/// A file line in a preview: a flagged script or executable reads in the warning colour.
pub fn preview_file_row(
    rel_path: &str,
    bytes: f64,
    flagged: bool,
    icon_when_clean: bool,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let mark: Option<AnyElement> = if flagged {
        Some(
            div()
                .text_color(t.warn_ink)
                .child(icon(Key::Warning, Size::Sm))
                .into_any_element(),
        )
    } else if icon_when_clean {
        Some(
            div()
                .text_color(t.ink_dim)
                .child(icon(Key::Doc, Size::Sm))
                .into_any_element(),
        )
    } else {
        None
    };
    div()
        .h(px(32.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .children(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Meta)
                .text_color(if flagged { t.warn_ink } else { t.ink })
                .child(rel_path.to_string()),
        )
        .child(
            div()
                .flex_none()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(super::format_bytes(bytes)),
        )
}
