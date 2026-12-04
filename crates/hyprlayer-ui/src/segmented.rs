//! `SegmentedControl variant="bordered"`: a toolbar toggle that sits on a panel.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, FontWeight, InteractiveElement as _, MouseButton, SharedString, Stateful,
    Styled as _,
};

use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

/// One option of a `bordered` row; the caller adds its label and `on_click`.
pub fn segment(id: impl Into<SharedString>, on: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id.into())
        .relative()
        .h(zpx(20.0))
        // `px-2` less the border that stands in for `ring-inset`, so the pick doesn't widen.
        .px(zpx(7.0))
        .flex()
        .items_center()
        .rounded(zpx(2.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .typed(Type::Ui)
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .map(|el| match on {
            true => el
                .bg(t.accent_soft)
                .border_color(t.edge)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink),
            false => el
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink_dim)
                .hover(move |s| s.text_color(t.ink)),
        })
}

pub fn bordered(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(2.0))
        .p(zpx(2.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
}
