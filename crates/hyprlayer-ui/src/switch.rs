//! Switch and toggle controls: standard 34×18 accent switch and compact 28×16 muted toggle.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, ElementId, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _,
};

use crate::button::Click;
use crate::scale::zpx;
use crate::theme::{mode, tokens, Mode};
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

/// The 34×18 switch track and knob, shared by `switch`, `toggle`, and `toggle_row`.
pub fn track(on: bool, cx: &App) -> Div {
    let t = tokens(cx);
    // `--color-track`: ink-dim over the panel, lighter on a light theme.
    let off = match mode(cx) {
        Mode::Light => 0.267,
        Mode::Dark => 0.55,
    };
    div()
        .flex_none()
        .w(zpx(34.0))
        .h(zpx(18.0))
        .p(zpx(3.0))
        .flex()
        .when(on, |el| el.justify_end())
        .rounded_full()
        .bg(if on {
            t.accent
        } else {
            t.panel.blend(t.ink_dim.opacity(off))
        })
        .child(div().size(zpx(12.0)).rounded_full().bg(t.accent_ink))
}

/// Interactive 34×18 switch with click handler (`settings/ui.rs` `switch`).
pub fn switch(
    id: impl Into<SharedString>,
    on: bool,
    disabled: bool,
    flip: Click,
    cx: &App,
) -> Stateful<Div> {
    let id = id.into();
    tracked(
        id.clone(),
        track(on, cx)
            .id(ElementId::Name(id))
            .relative()
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_click(move |_, window, cx| flip(window, cx))
            }),
    )
}

/// 34×18 toggle without an attached click handler (`workshop/chrome.rs` `toggle`).
pub fn toggle(id: impl Into<SharedString>, on: bool, enabled: bool, cx: &App) -> Stateful<Div> {
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex_none()
            .flex()
            .map(|el| {
                if enabled {
                    el.cursor_pointer()
                } else {
                    el.opacity(0.5)
                }
            })
            .child(track(on, cx)),
    )
}

/// 34×18 toggle with a left-aligned body label filling the row (`workshop/chrome.rs` `toggle_row`).
pub fn toggle_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .cursor_pointer()
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(tokens(cx).ink)
                    .child(label.into()),
            )
            .child(track(on, cx)),
    )
}

/// Compact 28×16 muted toggle (`plan/widgets.rs` `toggle`); off and disabled stay dim, never accent.
pub fn compact(id: impl Into<SharedString>, on: bool, enabled: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .flex_none()
            .w(zpx(28.0))
            .h(zpx(16.0))
            .p(zpx(2.0))
            .rounded(zpx(8.0))
            .flex()
            .items_center()
            .border_1()
            .border_color(if on { t.ink_2 } else { t.edge })
            .when(on, |el| el.bg(t.ink_2).justify_end())
            .when(!enabled, |el| el.opacity(0.5))
            .when(enabled, |el| el.cursor_pointer())
            .child(
                div()
                    .size(zpx(10.0))
                    .rounded(zpx(5.0))
                    .bg(if on { t.panel } else { t.ink_4 }),
            ),
    )
}
