//! The `components/ui.tsx` pieces only the prompt screens draw: `Kbd`, `ChordPill` and the code
//! chips.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, App, Div, Hsla, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::chord;

pub fn mac() -> bool {
    cfg!(target_os = "macos")
}

/// `Kbd`'s chip.
pub fn kbd(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel.opacity(0.7))
        .px(px(6.0))
        .py(px(2.0))
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .child(text.into())
}

/// `ChordHint`: the formatted chord, no chip.
pub fn chord_hint(c: &str, cx: &App) -> Div {
    div()
        .flex_none()
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tokens(cx).ink_dim)
        .child(chord::format(c, mac()))
}

/// `ChordPill`: a shortcut shown as a field's value.
pub fn chord_pill(c: Option<&str>, cx: &App) -> Div {
    let t = tokens(cx);
    match c {
        None => div()
            .typed(Type::Ui)
            .italic()
            .text_color(t.ink_dim)
            .child("Not set"),
        Some(c) => div()
            .flex()
            .items_center()
            .rounded(px(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .px(px(10.0))
            .py(px(6.0))
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.ink)
            .child(chord::format(c, mac())),
    }
}

/// A field's uppercase caption (`text-label text-ink-dim`).
pub fn label(text: &str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text.to_uppercase())
}

/// A `<code>` token chip in `tint`.
pub fn code_chip(text: impl Into<SharedString>, tint: Hsla) -> Div {
    div()
        .flex_none()
        .rounded(px(4.0))
        .bg(tint.opacity(0.15))
        .px(px(6.0))
        .py(px(2.0))
        .typed(Type::UiSm)
        .font_family(hyprlayer_ui::fonts::MONO)
        .text_color(tint)
        .child(text.into())
}

/// A disabled `Button` at half strength; the caller leaves off `on_click`.
pub fn idle(el: Stateful<Div>, enabled: bool) -> Stateful<Div> {
    el.when(!enabled, |el| el.opacity(0.5).cursor_default())
}

/// The list header's 24px icon buttons.
pub fn icon_button(id: &'static str, glyph: Key, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id)
        .relative()
        .size(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .text_color(t.ink_dim)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        .child(icon(glyph, Size::Sm))
}
