//! The small controls the plan and goal tabs share: a segmented picker, a toggle, a task box,
//! a chip and the inline error.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;

/// One option of a segmented picker; the caller adds `on_click`.
pub fn segment(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .h(zpx(24.0))
            .px(zpx(8.0))
            .flex()
            .items_center()
            .rounded(zpx(3.0))
            .cursor_pointer()
            .typed(Type::Ui)
            .text_color(if on { t.ink } else { t.ink_dim })
            .when(on, |el| el.bg(t.panel_2))
            .hover(move |s| s.text_color(t.ink))
            .child(label.into()),
    )
}

pub fn segmented(segments: impl IntoIterator<Item = Stateful<Div>>, cx: &App) -> Div {
    div()
        .flex()
        .flex_none()
        .gap(zpx(2.0))
        .p(zpx(2.0))
        .rounded(zpx(5.0))
        .border_1()
        .border_color(tokens(cx).edge)
        .children(segments)
}

/// A switch; the caller adds `on_click`. Off and disabled read dim, never accent.
pub fn toggle(id: impl Into<SharedString>, on: bool, enabled: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .flex_none()
            .w(zpx(28.0))
            .h(zpx(16.0))
            .p(zpx(2.0))
            .rounded(zpx(8.0))
            .flex()
            .items_center()
            .border_1()
            .border_color(if on { t.ink_2 } else { t.edge })
            .when(on, |el| el.bg(t.ink_2).justify_end())
            .when(!enabled, |el| el.opacity(0.5))
            .when(enabled, |el| el.cursor_pointer())
            .child(
                div()
                    .size(zpx(10.0))
                    .rounded(zpx(5.0))
                    .bg(if on { t.panel } else { t.ink_4 }),
            ),
    )
}

pub fn task_box(done: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .mt(zpx(1.0))
        .size(zpx(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .when(done, |el| {
            el.bg(t.ok)
                .text_color(t.accent_ink)
                .child(icon(Key::Check, Size::Xs))
        })
        .when(!done, |el| el.border_1().border_color(t.edge))
}

/// The stage badge and the plan doc's chips, both `leading-none` in the webview.
pub fn chip(label: impl Into<SharedString>, bg: Hsla, ink: Hsla) -> Div {
    div()
        .flex_none()
        .px(zpx(9.0))
        .py(zpx(3.0))
        .rounded(zpx(3.0))
        .bg(bg)
        .text_color(ink)
        .typed(Type::UiSm)
        .leading_none(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// A failed call's message and remedy under the header, until dismissed or the next try.
pub fn error_note(
    id: &'static str,
    error: &UiError,
    on_dismiss: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let text = match &error.remedy {
        Some(remedy) => format!("{} {remedy}", error.message),
        None => error.message.clone(),
    };
    tracked(
        id,
        div()
            .relative()
            .mx(zpx(18.0))
            .my(zpx(8.0))
            .px(zpx(10.0))
            .py(zpx(8.0))
            .flex()
            .items_start()
            .gap(zpx(8.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.bad.opacity(0.4))
            .typed(Type::Body)
            .text_color(t.bad_ink)
            .child(icon(Key::Warning, Size::Xs))
            .child(div().flex_1().min_w_0().child(text))
            .child(tracked(
                format!("{id}-dismiss"),
                div()
                    .id(SharedString::from(format!("{id}-dismiss")))
                    .relative()
                    .cursor_pointer()
                    .text_color(t.ink_4)
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(on_dismiss)
                    .child(icon(Key::Close, Size::Xs)),
            )),
    )
    .into_any_element()
}
