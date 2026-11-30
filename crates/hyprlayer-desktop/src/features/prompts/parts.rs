//! The `components/ui.tsx` pieces the prompt screens draw: `Kbd`, `Badge`, `Card`, `ChordPill`,
//! `ErrorNote`, the code chips and a `Popover` menu.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, px, AnyElement, App, ClickEvent, Div, ElementId, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::chord;
use crate::error::UiError;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Dim,
}

/// `Badge`.
pub fn badge(text: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let (bg, ink) = match tone {
        Tone::Ok => (t.ok.opacity(0.15), t.ok),
        Tone::Warn => (t.warn.opacity(0.15), t.warn_ink),
        Tone::Dim => (t.edge.opacity(0.6), t.ink_dim),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(3.0))
        .px(px(6.0))
        .py(px(2.0))
        .bg(bg)
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(ink)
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

/// `Card`.
pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .rounded(px(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .p(px(16.0))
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

/// `ErrorNote`, dismissable.
pub fn error_note(
    id: &'static str,
    error: &UiError,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let dismiss = format!("{id}-dismiss");
    tracked(
        id,
        div()
            .relative()
            .rounded(px(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.3))
            .bg(t.bad.opacity(0.1))
            .p(px(12.0))
            .pr(px(32.0))
            .typed(Type::Body)
            .child(div().text_color(t.bad).child(error.message.clone()))
            .children(
                error
                    .remedy
                    .clone()
                    .map(|r| div().mt(px(4.0)).text_color(t.ink_dim).child(r)),
            )
            .child(tracked(
                dismiss.clone(),
                div()
                    .id(SharedString::from(dismiss))
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .size(px(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.0))
                    .cursor_pointer()
                    .text_color(t.bad.opacity(0.7))
                    .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                    .on_click(on_dismiss)
                    .child(icon(Key::Close, Size::Xs)),
            )),
    )
    .into_any_element()
}

/// A floating `Popover` under its trigger: a click outside closes it.
pub fn menu(
    id: &'static str,
    min_width: f32,
    items: Vec<AnyElement>,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let size = window.viewport_size();
    let backdrop = deferred(
        anchored().position(gpui::point(px(0.0), px(0.0))).child(
            div()
                .id(ElementId::Name(format!("{id}-backdrop").into()))
                .w(size.width)
                .h(size.height)
                .occlude()
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    on_dismiss(window, cx)
                }),
        ),
    )
    .with_priority(1);
    let panel = deferred(
        anchored()
            .snap_to_window_with_margin(px(8.0))
            .child(tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .mt(px(4.0))
                    .min_w(px(min_width))
                    .max_h(px(288.0))
                    .overflow_y_scroll()
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .p(px(4.0))
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )),
    )
    .with_priority(2);
    div().child(backdrop).child(panel)
}

/// `MenuItem`; the caller adds `on_click`.
pub fn menu_item(id: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    div()
        .id(id)
        .relative()
        .w_full()
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(3.0))
        .px(px(10.0))
        .py(px(6.0))
        .typed(Type::Ui)
        .text_color(t.ink_2)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.5)))
}
