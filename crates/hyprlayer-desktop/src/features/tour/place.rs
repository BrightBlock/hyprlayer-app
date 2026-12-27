//! `place.ts`: where the coach mark goes beside its anchor.

use gpui::{Bounds, Pixels, Size, point, size};

use super::steps::Side;

const GAP: f32 = 10.0;
/// The room the coach keeps from the layer's edges, in CSS px.
pub(super) const MARGIN: f32 = 8.0;
const MIN_HEIGHT: f32 = 120.0;
const CARET: f32 = 9.0;
const CARET_INSET: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub left: f32,
    pub top: f32,
    pub side: Side,
    /// The caret's offset along the edge that faces the anchor.
    pub caret: f32,
}

struct Rect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect {
        left: f32::from(b.origin.x),
        top: f32::from(b.origin.y),
        width: f32::from(b.size.width),
        height: f32::from(b.size.height),
    }
}

fn room(a: &Rect, side: Side, view: (f32, f32)) -> f32 {
    match side {
        Side::Top => a.top - GAP - MARGIN,
        Side::Bottom => view.1 - (a.top + a.height) - GAP - MARGIN,
        Side::Left => a.left - GAP - MARGIN,
        Side::Right => view.0 - (a.left + a.width) - GAP - MARGIN,
    }
}

pub fn max_height_for(anchor: Bounds<Pixels>, side: Side, view: Size<Pixels>) -> f32 {
    let view = (f32::from(view.width), f32::from(view.height));
    let cap = (view.1 - 2.0 * MARGIN).max(0.0);
    let fit = match side {
        Side::Top | Side::Bottom => room(&rect(anchor), side, view),
        Side::Left | Side::Right => cap,
    };
    fit.max(MIN_HEIGHT).min(cap)
}

fn need(side: Side, panel: (f32, f32)) -> f32 {
    match side {
        Side::Top | Side::Bottom => panel.1,
        Side::Left | Side::Right => panel.0,
    }
}

fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.min(lo.max(hi)).max(lo)
}

/// Beside `anchor` on `preferred`, flipping when that side lacks room, inside the viewport.
pub fn place_coach(
    anchor: Bounds<Pixels>,
    panel: Size<Pixels>,
    preferred: Side,
    view: Size<Pixels>,
) -> Placement {
    let a = rect(anchor);
    let panel = (f32::from(panel.width), f32::from(panel.height));
    let view = (f32::from(view.width), f32::from(view.height));
    let sides = [
        preferred,
        preferred.opposite(),
        Side::Top,
        Side::Bottom,
        Side::Left,
        Side::Right,
    ];
    let side = sides
        .into_iter()
        .find(|&s| room(&a, s, view) >= need(s, panel))
        .unwrap_or(preferred);
    let cx = a.left + a.width / 2.0;
    let cy = a.top + a.height / 2.0;
    let (left, top, caret) = match side {
        Side::Top | Side::Bottom => {
            let left = clamp(cx - panel.0 / 2.0, MARGIN, view.0 - panel.0 - MARGIN);
            let top = if side == Side::Top {
                a.top - GAP - panel.1
            } else {
                a.top + a.height + GAP
            };
            let top = clamp(top, MARGIN, view.1 - panel.1 - MARGIN);
            let caret = clamp(
                cx - left - CARET / 2.0,
                CARET_INSET,
                panel.0 - CARET_INSET - CARET,
            );
            (left, top, caret)
        }
        Side::Left | Side::Right => {
            let top = clamp(cy - panel.1 / 2.0, MARGIN, view.1 - panel.1 - MARGIN);
            let left = if side == Side::Left {
                a.left - GAP - panel.0
            } else {
                a.left + a.width + GAP
            };
            let left = clamp(left, MARGIN, view.0 - panel.0 - MARGIN);
            let caret = clamp(
                cy - top - CARET / 2.0,
                CARET_INSET,
                panel.1 - CARET_INSET - CARET,
            );
            (left, top, caret)
        }
    };
    Placement {
        left,
        top,
        side,
        caret,
    }
}

/// An anchor off screen or collapsed to nothing can't be pointed at.
pub fn is_visible(b: Bounds<Pixels>, view: Size<Pixels>) -> bool {
    let r = rect(b);
    let (w, h) = (f32::from(view.width), f32::from(view.height));
    r.width > 0.0
        && r.height > 0.0
        && r.left < w
        && r.top < h
        && r.left + r.width > 0.0
        && r.top + r.height > 0.0
}

/// `rect` grown by `by` on every side, as the highlight's outline is.
pub fn grow(b: Bounds<Pixels>, by: f32) -> Bounds<Pixels> {
    Bounds::new(
        point(b.origin.x - gpui::px(by), b.origin.y - gpui::px(by)),
        size(
            b.size.width + gpui::px(2.0 * by),
            b.size.height + gpui::px(2.0 * by),
        ),
    )
}
