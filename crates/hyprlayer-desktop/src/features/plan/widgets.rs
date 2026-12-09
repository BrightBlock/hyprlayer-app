//! The small controls the plan and goal tabs share: a segmented picker, a toggle, a task box,
//! a chip and the inline error.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub use crate::error::error_banner as error_note;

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
