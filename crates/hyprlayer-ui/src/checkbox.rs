//! A checkbox as `accent-accent` draws a native one.

use gpui::prelude::FluentBuilder as _;
use gpui::{App, Div, ParentElement as _, Styled as _, div};

use crate::icon::{Key, Size, icon};
use crate::scale::zpx;
use crate::theme::tokens;

pub fn checkbox(on: bool, size: f32, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex_none()
        .size(zpx(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .border_1()
        .border_color(if on { t.accent } else { t.ink_dim })
        .text_color(t.accent_ink)
        .when(on, |d| d.bg(t.accent).child(icon(Key::Check, Size::Xs)))
}
