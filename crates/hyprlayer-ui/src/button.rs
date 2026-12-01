//! Buttons recede into their surface (bordered, panel-2 on hover); only a committing action is
//! filled, and a destructive one is red (ADR-0006 "Icon buttons", the subtle-chrome rule).

use crate::scale::zpx;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, ElementId, FontWeight, InteractiveElement, ParentElement, SharedString,
    Stateful, Styled,
};

use crate::icon::{icon, Key, Size};
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Subtle,
    /// `Button`'s default `ghost`: bordered on panel-2.
    Ghost,
    Primary,
    Danger,
}

/// A positioned 28px button labelled like `Button size="sm"`; the caller adds `on_click`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: Variant,
    cx: &App,
) -> Stateful<Div> {
    frame(id, variant, cx).child(label.into())
}

/// `button` with a leading icon, as `<Button><Icon size="sm" />label</Button>`.
pub fn with_icon(
    id: impl Into<ElementId>,
    key: Key,
    label: impl Into<SharedString>,
    variant: Variant,
    cx: &App,
) -> Stateful<Div> {
    frame(id, variant, cx)
        .child(icon(key, Size::Sm))
        .child(label.into())
}

fn frame(id: impl Into<ElementId>, variant: Variant, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let base = div()
        .id(id)
        .relative()
        .h(zpx(28.0))
        .px(zpx(12.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer();
    match variant {
        Variant::Subtle => base
            .border_1()
            .border_color(t.edge)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.panel_2)),
        Variant::Ghost => base
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.edge.opacity(0.6))),
        Variant::Primary => base
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover)),
        Variant::Danger => base
            .bg(t.bad)
            .text_color(gpui::white())
            .hover(move |s| s.opacity(0.9)),
    }
}

/// `IconButton`, the 32px chrome tier; the caller adds the glyph and, unless `disabled`, `on_click`.
pub fn icon_button(
    id: impl Into<ElementId>,
    active: bool,
    disabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let base = div()
        .id(id)
        .relative()
        .size(zpx(32.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0));
    match (active, disabled) {
        (true, _) => base.bg(t.panel_2).text_color(t.ink).cursor_pointer(),
        (false, true) => base.text_color(t.ink_dim),
        (false, false) => base
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink)),
    }
    .when(disabled, |b| b.opacity(0.5))
}

/// `Button size="sm"`'s `h-6 px-2`.
pub fn sm(button: Stateful<Div>) -> Stateful<Div> {
    button.h(zpx(24.0)).px(zpx(8.0))
}
