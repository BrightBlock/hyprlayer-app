//! `ErrorNote`: a failed call's message in the bad tone, its remedy beneath.

use gpui::{
    div, App, ClickEvent, Div, ElementId, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window,
};

use crate::icon::{icon, Key, Size};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::track::tracked;
use crate::type_scale::{Type, Typed};

pub fn error_note(message: impl Into<SharedString>, remedy: Option<String>, cx: &App) -> Div {
    note(message.into(), remedy, false, cx)
}

/// With the corner close; `id` tracks it.
pub fn dismissible(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    remedy: Option<String>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let id = id.into();
    note(message.into(), remedy, true, cx).child(tracked(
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
    ))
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
