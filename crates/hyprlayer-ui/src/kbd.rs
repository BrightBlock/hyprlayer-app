//! Keyboard shortcut chips (`Kbd` in `components/ui.tsx`).

use gpui::{
    div, AnyElement, Div, FontWeight, IntoElement as _, ParentElement as _, SharedString,
    Styled as _,
};

use crate::scale::zpx;
use crate::theme::Tokens;
use crate::type_scale::{Type, Typed as _};

const MAC: bool = cfg!(target_os = "macos");

/// `Kbd` chip styled with `Type::Meta` over a translucent `panel` surface.
pub fn kbd(text: impl Into<SharedString>, t: &Tokens) -> Div {
    frame(t).child(text.into())
}

/// `Kbd` chip at medium weight, matching `ChordHint`'s 0.14em per-glyph tracking on macOS.
pub fn chord(chord: &str, t: &Tokens) -> Div {
    let keys: Vec<AnyElement> = if MAC {
        let track = zpx(Type::Meta.spec().size * 0.14);
        chord
            .chars()
            .map(|key| div().pr(track).child(key.to_string()).into_any_element())
            .collect()
    } else {
        vec![chord.to_string().into_any_element()]
    };
    frame(t)
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .children(keys)
}

fn frame(t: &Tokens) -> Div {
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
}
