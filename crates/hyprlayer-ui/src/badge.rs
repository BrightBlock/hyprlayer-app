//! Semantic badges, review pills/tags, and stage chips.

use gpui::prelude::FluentBuilder as _;
use gpui::{App, Div, FontWeight, Hsla, ParentElement as _, SharedString, Styled as _, div};

use crate::scale::zpx;
use crate::theme::{Ground, Tokens, tokens};
use crate::type_scale::{Type, Typed as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Dim,
    Accent,
}

/// `Badge`: a filled tag tinted by its tone (`px-1.5 py-0.5 text-ui font-medium`).
pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let (bg, ink) = match tone {
        Tone::Ok => (t.ok.opacity(0.15), t.ok),
        Tone::Warn => (t.warn.opacity(0.15), t.warn_ink),
        Tone::Bad => (t.bad.opacity(0.15), t.bad),
        Tone::Dim => (t.edge.opacity(0.6), t.ink_dim),
        Tone::Accent => (t.panel_2, t.ink),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .when(tone == Tone::Accent, |el| {
            el.border_1().border_color(t.edge)
        })
        .bg(bg)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

/// Compact soft-tinted pill (`py-px`, `0.12` alpha) used in review headers and thread cards.
pub fn soft(label: impl Into<SharedString>, tone: Tone, ground: Ground, t: &Tokens) -> Div {
    soft_pill(label, tone, ground, t)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
}

/// Compact `Type::Meta` semibold tag matching `soft`'s palette.
pub fn tag(label: impl Into<SharedString>, tone: Tone, ground: Ground, t: &Tokens) -> Div {
    soft_pill(label, tone, ground, t)
        .typed(Type::Meta)
        .font_weight(FontWeight::SEMIBOLD)
}

fn soft_pill(label: impl Into<SharedString>, tone: Tone, ground: Ground, t: &Tokens) -> Div {
    let (bg, ink): (Hsla, Hsla) = match tone {
        Tone::Dim => (t.fill(ground), t.ink_dim),
        Tone::Accent => (t.accent_soft, t.accent),
        Tone::Warn => (t.warn.opacity(0.12), t.warn_ink),
        Tone::Ok => (t.ok.opacity(0.12), t.ok),
        Tone::Bad => (t.bad.opacity(0.12), t.bad_ink),
    };
    div()
        .flex_none()
        .px(zpx(6.0))
        .py(zpx(1.0))
        .rounded(zpx(3.0))
        .whitespace_nowrap()
        .bg(bg)
        .text_color(ink)
        .child(label.into())
}

/// A `leading-none` semibold chip (`px-[9px] py-[3px] text-ui-sm`) for stage badges and plan tags.
pub fn chip(label: impl Into<SharedString>, bg: Hsla, ink: Hsla) -> Div {
    div()
        .flex_none()
        .px(zpx(9.0))
        .py(zpx(3.0))
        .rounded(zpx(3.0))
        .bg(bg)
        .text_color(ink)
        .typed(Type::UiSm)
        .leading_none(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}
