//! Buttons recede into their surface (bordered, panel-2 on hover); only a committing action is
//! filled, and a destructive one is red (ADR-0006 "Icon buttons", the subtle-chrome rule).

use std::rc::Rc;

use crate::scale::zpx;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, ElementId, FontWeight, Hsla, InteractiveElement, ParentElement, SharedString,
    Stateful, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::Disableable as _;

use crate::icon::{icon, spinner, Key, Size};
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn click(f: impl Fn(&mut Window, &mut App) + 'static) -> Click {
    Rc::new(f)
}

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

/// An unlabelled `button`; the caller adds its children, as a busy one's spinner first.
pub fn bare(id: impl Into<ElementId>, variant: Variant, cx: &App) -> Stateful<Div> {
    frame(id, variant, cx)
}

/// The webview's `disabled:opacity-50` on an accent fill. GPUI fades each primitive on its own, so
/// element opacity would leave the label lighter than the group fade does.
pub fn faded_primary<E: Styled>(el: E, cx: &App) -> E {
    el.bg(tokens(cx).accent.opacity(0.5))
        .border_color(gpui::transparent_black())
        .text_color(faded_ink(cx))
}

fn faded_ink(cx: &App) -> Hsla {
    let t = tokens(cx);
    t.panel.blend(t.accent_ink.opacity(0.5))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Primary,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Sm,
    Md,
}

/// `<Button variant size>` from `ui.tsx`: md is `px-3 py-1.5 text-body`, sm `h-6 px-2 text-ui`.
pub fn web_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    scale: Scale,
    cx: &App,
) -> Stateful<Div> {
    web_button_state(id, label, look, scale, false, false, cx)
}

/// `web_button` with `Button`'s `busy` (a spinner before the label) and `disabled`, both at half
/// opacity without hover; the caller leaves `on_click` off while either holds.
pub fn web_button_state(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    scale: Scale,
    busy: bool,
    disabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let (sized, spin) = match scale {
        Scale::Md => (
            div()
                .px(zpx(12.0))
                .py(zpx(6.0))
                .gap(zpx(8.0))
                .typed(Type::Body),
            Size::Sm,
        ),
        Scale::Sm => (
            div()
                .h(zpx(24.0))
                .px(zpx(8.0))
                .gap(zpx(6.0))
                .typed(Type::Ui),
            Size::Xs,
        ),
    };
    let inert = busy || disabled;
    let base = sized
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .rounded(zpx(3.0))
        .border_1()
        .font_weight(FontWeight::MEDIUM)
        .when(!inert, |b| b.cursor_pointer())
        .when(inert && look != Look::Primary, |b| b.opacity(0.5));
    let (border, bg, ink, hover) = match look {
        Look::Primary => (t.accent, Some(t.accent), t.accent_ink, t.accent_hover),
        Look::Ghost => (t.edge, Some(t.panel_2), t.ink, t.edge.opacity(0.6)),
        Look::Danger => (t.bad.opacity(0.25), None, t.bad_ink, t.bad.opacity(0.1)),
    };
    base.border_color(border)
        .when_some(bg, |b, bg| b.bg(bg))
        .text_color(ink)
        .when(!inert, |b| b.hover(move |s| s.bg(hover)))
        .when(inert && look == Look::Primary, |b| faded_primary(b, cx))
        .when(busy, |b| {
            b.child(spinner(
                spin,
                match look {
                    Look::Primary => faded_ink(cx),
                    _ => ink,
                },
            ))
        })
        .child(label.into())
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

/// Primary styling for `gpui_component::button::Button` that keeps Tauri's `bg-accent
/// text-accent-ink` disabled look (`opacity-50`) instead of gpui-component's `muted_foreground`.
pub fn primary(button: Button, disabled: bool, cx: &App) -> Button {
    let button = button.primary().disabled(disabled);
    if !disabled {
        return button;
    }
    faded_primary(button, cx)
}
