//! Cards, divided setting rows, labeled fields, empty states, and inline code prose.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, FontWeight, Hsla, IntoElement, ParentElement as _, SharedString,
    Styled as _, StyledText, TextRun, div,
};

use crate::fonts;
use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

/// `Card`: flex-column card with 16px padding (`settings/ui.rs` and `library/card.rs`).
pub fn card(cx: &App) -> Div {
    panel(cx).flex().flex_col()
}

/// Padded card without flex layout (`workshop/chrome.rs` `card`).
pub fn panel(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .p(zpx(16.0))
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

/// Full-width unpadded card (`SettingsCard flush`), handing padding to its rows.
pub fn flush(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

pub fn card_title(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Title)
        .text_color(tokens(cx).ink)
        .child(title.into())
}

/// `SettingsCard`'s header: title, optional description, and 12px bottom spacing.
pub fn card_head(title: impl Into<SharedString>, description: Option<&str>, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(zpx(4.0))
        .pb(zpx(12.0))
        .child(card_title(title, cx))
        .when_some(description.map(str::to_string), |el, d| {
            el.child(card_desc(d, cx))
        })
}

/// `SETTINGS_CARD_DESCRIPTION`.
pub fn card_desc(text: impl Into<SharedString>, cx: &App) -> Div {
    copy(text, cx).line_height(gpui::relative(1.65))
}

/// Dim UI copy beneath a heading or row title.
pub fn copy(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_dim)
        .child(text.into())
}

/// `divide-y divide-edge/50`: a rule between the rows present, none outside them.
pub fn rows(items: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    divided(items, tokens(cx).edge.opacity(0.5))
}

pub fn divided(items: impl IntoIterator<Item = AnyElement>, rule: Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .children(items.into_iter().enumerate().map(|(i, el)| {
            div()
                .when(i > 0, |d| d.border_t_1().border_color(rule))
                .child(el)
        }))
}

pub fn row(
    title: impl Into<SharedString>,
    detail: Option<&str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let detail = detail.map(|d| copy(d.to_string(), cx).into_any_element());
    row_with(title, detail, control, cx)
}

/// `SettingRow` whose detail is more than a line of copy.
pub fn row_with(
    title: impl Into<SharedString>,
    detail: Option<AnyElement>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let detailed = detail.is_some();
    div()
        .flex()
        .map(|row| match detailed {
            true => row.items_start(),
            false => row.items_center(),
        })
        .justify_between()
        .gap(zpx(16.0))
        .py(zpx(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(zpx(2.0))
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(title.into()),
                )
                .children(detail),
        )
        .child(
            div()
                .flex_none()
                .when(detailed, |control| control.pt(zpx(2.0)))
                .child(control),
        )
}

/// `Field`: a dim label over its control.
pub fn labeled(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .mb(zpx(4.0))
                .typed(Type::Ui)
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens(cx).ink_dim)
                .child(label.into()),
        )
        .child(control)
}

/// `EmptyState`: centered title container inside a panel.
pub fn empty_state(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .p(zpx(48.0))
        .child(
            div()
                .typed(Type::Title)
                .text_color(tokens(cx).ink)
                .child(title.into()),
        )
}

/// Prose with one `<code>` span, wrapping as one paragraph.
pub fn with_code(before: &str, code: &str, after: &str, color: Hsla) -> StyledText {
    let run = |len: usize, family: &'static str| TextRun {
        len,
        font: gpui::font(family),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    StyledText::new(format!("{before}{code}{after}")).with_runs(vec![
        run(before.len(), fonts::sans().family),
        run(code.len(), fonts::mono().family),
        run(after.len(), fonts::sans().family),
    ])
}
