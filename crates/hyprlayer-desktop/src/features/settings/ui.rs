//! The settings controls (`components/ui.tsx`), delegating shared primitives to `hyprlayer-ui`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, ElementId, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub use crate::error::{dismiss_error, error_note, error_note_with};
pub use hyprlayer_ui::button::{click, Click};
pub use hyprlayer_ui::card::{
    card, card_desc, card_head, card_title, copy, divided, labeled, row, row_with, rows,
};
pub use hyprlayer_ui::field::{field, input, meta_input, number, Committed, Field, Spin};
pub use hyprlayer_ui::segmented::{pick, segmented, segmented_with, Pick};
pub use hyprlayer_ui::select::{select, select_as, Choice, Menus};
pub use hyprlayer_ui::switch::{switch, track};

/// `SettingsNav`'s group heading: the label token in bold ink, uppercased, with the first group's
/// shorter top padding (the rest sit under a divider).
pub fn nav_group_heading(id: impl Into<SharedString>, label: &str, first: bool, cx: &App) -> Div {
    tracked(
        id,
        div()
            .relative()
            .px(zpx(10.0))
            .pt(zpx(if first { 14.0 } else { 16.0 }))
            .pb(zpx(6.0))
            .typed(Type::Label)
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(tokens(cx).ink)
            .child(label.to_uppercase()),
    )
}

pub fn note(text: impl Into<SharedString>, bad: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .typed(Type::Ui)
        .text_color(if bad { t.bad_ink } else { t.ink_dim })
        .child(text.into())
}

/// `Button`'s ghost variant; `disabled` drops the click.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    icon_label_button(id, None, label, disabled, on, cx)
}

/// `button` led by a small glyph, as `<Icon size="sm" /> Add models`.
pub fn icon_label_button(
    id: impl Into<SharedString>,
    key: Option<Key>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.ink)
            .when_some(key, |el, k| el.child(icon(k, Size::Sm)))
            .child(label.into())
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// `Button variant="primary"`; `busy` leads with a spinner and drops the click, as `disabled` does.
pub fn primary(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    busy: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent)
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.accent_ink)
            .when(busy, |el| {
                el.child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Loading, Size::Sm)),
                )
            })
            .child(label.into())
            .map(|el| {
                if disabled || busy {
                    el.opacity(0.5)
                } else {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.accent_hover))
                        .on_click(move |_, window, cx| on(window, cx))
                }
            }),
    )
}

/// `Button`'s `size="sm"`.
pub fn small(button: Stateful<Div>) -> Stateful<Div> {
    button
        .h(zpx(24.0))
        .px(zpx(8.0))
        .gap(zpx(6.0))
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
}

/// `IconButton` at the inline tier (24px), as the card rows use it.
pub fn icon_button(
    id: impl Into<SharedString>,
    key: Key,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .size(zpx(24.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .child(icon(key, Size::Sm))
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// `− value +  Reset`, ids `id:dec`, `id:inc`, `id:reset`.
pub fn stepper(
    id: &str,
    display: impl Into<SharedString>,
    (can_dec, can_inc, is_default): (bool, bool, bool),
    on: Pick,
    cx: &App,
) -> Div {
    let step = |which: &'static str, key: Key, enabled: bool| {
        let on = on.clone();
        icon_button(
            format!("{id}:{which}"),
            key,
            !enabled,
            click(move |window, cx| on(which, window, cx)),
            cx,
        )
    };
    let reset = on.clone();
    div()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .child(step("dec", Key::Decrease, can_dec))
        .child(
            div()
                .w(zpx(48.0))
                .flex()
                .justify_center()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink)
                .child(display.into()),
        )
        .child(step("inc", Key::Increase, can_inc))
        .child(div().ml(zpx(8.0)).child(small(button(
            format!("{id}:reset"),
            "Reset",
            is_default,
            click(move |window, cx| reset("reset", window, cx)),
            cx,
        ))))
}
