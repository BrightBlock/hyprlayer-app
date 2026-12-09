//! The plan tab's task box.

use gpui::prelude::FluentBuilder as _;
use gpui::{div, App, Div, ParentElement as _, Styled as _};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;

pub use crate::error::error_banner as error_note;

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
