//! Host-specific widgets (`work_status`, `remedy`, `rich`, `field`), delegating shared
//! primitives (`ActionButton`, `Modal`, `Card`, `row_icon_button`) to `hyprlayer-ui`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, Entity, HighlightStyle, Hsla, IntoElement, ParentElement as _,
    SharedString, Styled as _, StyledText, TextRun, div,
};
use gpui_component::FocusableExt as _;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::Size as IconSize;
use hyprlayer_ui::input::{Input, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;

pub use hyprlayer_ui::button::{
    ActionButton as Button, Look as Variant, OnClick, row_icon_button as icon_button,
};
pub use hyprlayer_ui::card::flush as card;
pub use hyprlayer_ui::dialog::{Modal, modal};

pub fn spinner(cx: &App) -> impl IntoElement {
    hyprlayer_ui::icon::spinner(IconSize::Xs, tokens(cx).ink_dim)
}

/// `WorkStatus`: a spinner and the step, with an ellipsis.
pub fn work_status(label: &str, cx: &App) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .child(spinner(cx))
        .child(
            div()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink_dim)
                .child(format!("{label}…")),
        )
}

/// `ErrorNote`.
pub fn error_note(id: &str, error: &UiError, cx: &App) -> AnyElement {
    crate::error::error_note_raw(id.to_string(), error, None, cx)
}

/// `Remedy`: a backticked command reads as code, to paste into a terminal. One paragraph, so
/// a long line wraps at the dialog's edge.
pub fn remedy(text: &str, cx: &App) -> Div {
    let t = tokens(cx);
    // Odd parts sat between backticks.
    let parts: Vec<(&str, bool)> = text
        .split('`')
        .enumerate()
        .filter(|(_, part)| !part.is_empty())
        .map(|(i, part)| (part, i % 2 == 1))
        .collect();
    let runs = parts
        .iter()
        .map(|(part, code)| {
            let (token, color) = match code {
                true => (Type::Meta, t.ink),
                false => (Type::Body, t.ink_dim),
            };
            TextRun {
                len: part.len(),
                font: gpui::font(token.spec().family),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }
        })
        .collect();
    let text: String = parts.iter().map(|(part, _)| *part).collect();
    div()
        .min_w_0()
        .typed(Type::Body)
        .text_color(t.ink_dim)
        .child(StyledText::new(text).with_runs(runs))
}

pub fn label(text: &str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text.to_uppercase())
}

/// One paragraph whose `(text, strong)` parts flow inline; strong parts take `strong`.
pub fn rich(token: Type, base: Hsla, strong: Hsla, parts: &[(&str, bool)]) -> Div {
    let text: String = parts.iter().map(|(part, _)| *part).collect();
    let highlights: Vec<_> = parts
        .iter()
        .scan(0, |start, (part, is_strong)| {
            let range = *start..*start + part.len();
            *start = range.end;
            Some((range, *is_strong))
        })
        .filter(|(_, is_strong)| *is_strong)
        .map(|(range, _)| {
            let style = HighlightStyle {
                color: Some(strong),
                ..Default::default()
            };
            (range, style)
        })
        .collect();
    div()
        .typed(token)
        .text_color(base)
        .child(StyledText::new(text).with_highlights(highlights))
}

/// `TextInput`: a destination field is monospace, and a refused value has a red border.
pub fn field(input: &Entity<InputState>, mono: bool, invalid: bool, cx: &App) -> Input {
    let t = tokens(cx);
    Input::new(input)
        .when(mono, |field| field.font_family(fonts::mono().family))
        .when(invalid, |field| {
            field.border_color(t.bad.opacity(0.6)).focus_ring(false)
        })
}

pub fn text(token: Type, color: Hsla, body: impl Into<SharedString>) -> Div {
    div().typed(token).text_color(color).child(body.into())
}
