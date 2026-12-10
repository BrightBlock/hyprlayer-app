//! `ErrorNote` and `Callout`: failed call notes, inline error banners, and toned callouts.

use gpui::{
    div, AnyElement, App, ClickEvent, Div, ElementId, InteractiveElement, IntoElement,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
};

use crate::badge::Tone;
use crate::icon::{icon, Key, Size};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::track::{tracked, tracked_with};
use crate::type_scale::{Type, Typed};

pub fn error_note(message: impl Into<SharedString>, remedy: Option<String>, cx: &App) -> Div {
    note(message.into(), remedy, false, cx)
}

/// With the corner close; `id` tracks the close button.
pub fn dismissible(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    remedy: Option<String>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let close = dismiss_error(id.into(), on_dismiss, cx);
    note(message.into(), remedy, true, cx).child(close)
}

/// Tracked `ErrorNote` with an optional pre-built close button.
pub fn tracked_error(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    remedy: Option<String>,
    dismiss: Option<Stateful<Div>>,
    cx: &App,
) -> Div {
    let body = note(message.into(), remedy, dismiss.is_some(), cx);
    tracked(id, body.children(dismiss))
}

/// The "Dismiss error" × in a bad note's top-right corner; its note pads its text clear of it.
pub fn dismiss_error(
    id: SharedString,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .absolute()
            .top(zpx(6.0))
            .right(zpx(6.0))
            .size(zpx(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.bad.opacity(0.7))
            .cursor_pointer()
            .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
            .on_click(on_dismiss)
            .child(icon(Key::Close, Size::Xs)),
    )
}

/// HTML whitespace collapsing: a CLI's line breaks read as spaces, as the webview shows them.
pub fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Inline error banner under a tab header, with warning icon and `<id>-dismiss` close button.
pub fn inline_error(
    id: &'static str,
    message: &str,
    remedy: Option<&str>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let text = match remedy {
        Some(remedy) => format!("{message} {remedy}"),
        None => message.to_string(),
    };
    tracked(
        id,
        div()
            .relative()
            .mx(zpx(18.0))
            .my(zpx(8.0))
            .px(zpx(10.0))
            .py(zpx(8.0))
            .flex()
            .items_start()
            .gap(zpx(8.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.bad.opacity(0.4))
            .typed(Type::Body)
            .text_color(t.bad_ink)
            .child(icon(Key::Warning, Size::Xs))
            .child(div().flex_1().min_w_0().child(text))
            .child(tracked_with(
                || format!("{id}-dismiss"),
                div()
                    .id(SharedString::from(format!("{id}-dismiss")))
                    .relative()
                    .cursor_pointer()
                    .text_color(t.ink_4)
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(on_dismiss)
                    .child(icon(Key::Close, Size::Xs)),
            )),
    )
    .into_any_element()
}

/// `Callout` in its warn or bad tone.
pub fn callout(tone: Tone, glyph: Key, body: impl IntoElement, cx: &App) -> Div {
    let t = tokens(cx);
    let (edge, bg, ink) = match tone {
        Tone::Bad => (t.bad.opacity(0.35), t.bad.opacity(0.1), t.bad),
        _ => (t.warn.opacity(0.35), t.warn.opacity(0.1), t.warn_ink),
    };
    div()
        .flex()
        .gap(zpx(10.0))
        .rounded(zpx(8.0))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .p(zpx(12.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(
            div()
                .flex_none()
                .pt(zpx(1.0))
                .text_color(ink)
                .child(icon(glyph, Size::Sm)),
        )
        .child(div().flex_1().min_w_0().child(body))
}

fn note(message: SharedString, remedy: Option<String>, closable: bool, cx: &App) -> Div {
    let t = tokens(cx);
    let message = div().text_color(t.bad).child(message);
    div()
        .relative()
        .p(zpx(12.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.bad.opacity(0.3))
        .bg(t.bad.opacity(0.1))
        .typed(Type::Body)
        .child(if closable {
            message.pr(zpx(20.0))
        } else {
            message
        })
        .children(remedy.map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)))
}
