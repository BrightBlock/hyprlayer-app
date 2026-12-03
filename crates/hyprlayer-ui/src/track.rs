//! Each tracked element's visible window bounds by id, re-recorded every frame, so the drive
//! bridge and tests can find, click and list what is painted.

use std::collections::BTreeMap;

use gpui::{
    canvas, div, AnyElement, AnyView, App, Bounds, Global, InteractiveElement, IntoElement,
    ParentElement, Pixels, SharedString, Styled, Window,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::tooltip::Tooltip;

use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

#[derive(Default)]
pub struct Tracker(BTreeMap<SharedString, Bounds<Pixels>>);

impl Global for Tracker {}

impl Tracker {
    /// Called by the root view at the top of its render, before this frame's elements record.
    pub fn clear(cx: &mut App) {
        cx.default_global::<Self>().0.clear();
    }

    pub fn find(cx: &App, id: &str) -> Option<Bounds<Pixels>> {
        cx.try_global::<Self>()?.0.get(id).copied()
    }

    pub fn ids(cx: &App) -> Vec<(SharedString, Bounds<Pixels>)> {
        cx.try_global::<Self>()
            .map(|t| t.0.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default()
    }
}

/// Records what a canvas paints without an element of its own; clipped-out parts are not recorded.
pub fn record(id: impl Into<SharedString>, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    let visible = bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        cx.default_global::<Tracker>().0.insert(id.into(), visible);
    }
}

/// `el` must be positioned (`relative` or `absolute`): the probe fills its padding box. Clipped-out parts
/// are not recorded, so a row scrolled out of its list is absent.
pub fn tracked<E: ParentElement + Styled>(id: impl Into<SharedString>, el: E) -> E {
    let id = id.into();
    el.child(
        canvas(
            move |bounds, window, cx| record(id, bounds, window, cx),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

/// A `title` attribute: the tooltip `find` reaches as `tooltip:<text>`.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| {
        let text = text.clone();
        Tooltip::element(move |_, _| {
            tracked(
                format!("tooltip:{text}"),
                div().relative().child(text.clone()),
            )
        })
        .build(window, cx)
    }
}

/// A popup menu item that `find` and `click` reach by `id`; gpui-component keys its own by index.
pub fn menu_item(id: impl Into<SharedString>, label: impl Into<SharedString>) -> PopupMenuItem {
    item(id.into(), label.into(), false)
}

/// `ContextMenuItem`'s `danger`.
pub fn danger_menu_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
) -> PopupMenuItem {
    item(id.into(), label.into(), true)
}

/// `ContextMenu`'s `min-w-44`; the ring gpui-component draws outside the menu adds the last 2px.
pub fn sized_menu(menu: PopupMenu, window: &Window) -> PopupMenu {
    menu.min_w(zpx(174.0).to_pixels(window.rem_size()))
}

/// `menu_item` with its own content in place of the label.
pub fn menu_row(
    id: impl Into<SharedString>,
    content: impl Fn(&App) -> AnyElement + 'static,
) -> PopupMenuItem {
    row(id.into(), false, content)
}

fn item(id: SharedString, label: SharedString, danger: bool) -> PopupMenuItem {
    row(id, danger, move |_| label.clone().into_any_element())
}

/// `ContextMenuItem`'s row. gpui-component pads each item 8px across and spaces items 2px apart,
/// so the row takes the padding back and hangs 2px into the gap below: rows start 5px in, 30px apart.
fn row(
    id: SharedString,
    danger: bool,
    content: impl Fn(&App) -> AnyElement + 'static,
) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        tracked(
            id.clone(),
            div()
                .relative()
                .flex_1()
                .mx(zpx(-8.0))
                .mb(zpx(-2.0))
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(3.0))
                .typed(Type::Body)
                .text_color(if danger { t.bad } else { t.ink })
                .hover(move |s| {
                    s.bg(if danger {
                        t.bad.opacity(0.1)
                    } else {
                        t.panel_2
                    })
                })
                .child(content(cx)),
        )
    })
}
