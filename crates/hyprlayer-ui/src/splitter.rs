//! `PaneSeparator`: the resize handle every split shares. Arrows, Home and End move it, and only
//! keyboard focus fills it; it never lights while hovered or dragged.

use std::rc::Rc;

use gpui::{
    App, Div, ElementId, InteractiveElement as _, KeyDownEvent, MouseButton, SharedString,
    Stateful, Styled as _, Window, div,
};

use crate::scale::zpx;
use crate::theme::tokens;

const STEP: f32 = 16.0;
const STEP_LARGE: f32 = 64.0;
pub const THICKNESS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
}

/// What the handle sizes: `grows` is 1 when the panel grows as the handle moves right or down,
/// -1 when it grows left or up.
#[derive(Clone, Copy, Debug)]
pub struct Extent {
    pub size: f32,
    pub min: f32,
    pub max: f32,
    pub grows: f32,
}

/// `keyedSize`: the size a key moves the handle to, none for any other key.
pub fn keyed_size(key: &str, shift: bool, axis: Axis, e: Extent) -> Option<f32> {
    let step = if shift { STEP_LARGE } else { STEP };
    let (back, forward) = match axis {
        Axis::X => ("left", "right"),
        Axis::Y => ("up", "down"),
    };
    let max = e.max.max(e.min);
    match key {
        k if k == back => Some((e.size - e.grows * step).clamp(e.min, max)),
        k if k == forward => Some((e.size + e.grows * step).clamp(e.min, max)),
        "home" => Some(e.min),
        "end" => Some(max),
        _ => None,
    }
}

/// The handle's strip, `THICKNESS` across; the caller places it and starts its drag.
pub fn handle(id: impl Into<SharedString>, axis: Axis) -> Stateful<Div> {
    let strip = div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        // WHY: half the strip lies over its neighbour, whose scrollbar would take the press too.
        .block_mouse_except_scroll()
        // A press starts a drag without taking focus from the composer or a terminal.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default());
    match axis {
        Axis::X => strip.w(zpx(THICKNESS)).cursor_col_resize(),
        Axis::Y => strip.h(zpx(THICKNESS)).cursor_row_resize(),
    }
}

/// `handle` whose keys move `extent`.
pub fn keyed(
    id: impl Into<SharedString>,
    axis: Axis,
    extent: Extent,
    resize: impl Fn(f32, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let resize = Rc::new(resize);
    let fill = tokens(cx).accent.opacity(0.6);
    let strip = handle(id, axis)
        .tab_index(0)
        .focus_visible(move |s| s.bg(fill));
    strip.on_key_down(move |e: &KeyDownEvent, window, cx| {
        if let Some(next) = keyed_size(&e.keystroke.key, e.keystroke.modifiers.shift, axis, extent)
        {
            cx.stop_propagation();
            resize(next, window, cx);
        }
    })
}
