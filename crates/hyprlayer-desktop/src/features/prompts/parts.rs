//! The `components/ui.tsx` pieces only the prompt screens draw: `Kbd`, `ChordPill` and the code
//! chips.

use gpui::{
    div, App, Div, Hsla, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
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
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel.opacity(0.7))
        .px(zpx(6.0))
        .py(zpx(2.0))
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
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            // `<kbd>` is mono; GPUI has no letter spacing, so the Mac's 0.1em tracking rides in the padding.
            .px(zpx(if mac() { 11.3 } else { 10.0 }))
            .py(zpx(6.0))
            .typed(Type::Body)
            .font_family(hyprlayer_ui::fonts::MONO)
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
        .rounded(zpx(4.0))
        .bg(tint.opacity(0.15))
        .px(zpx(6.0))
        .py(zpx(2.0))
        .typed(Type::UiSm)
        .font_family(hyprlayer_ui::fonts::MONO)
        .text_color(tint)
        .child(text.into())
}

/// The list header's 24px icon buttons.
pub fn icon_button(id: &'static str, glyph: Key, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id)
        .relative()
        .size(zpx(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .text_color(t.ink_dim)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        .child(icon(glyph, Size::Sm))
}
