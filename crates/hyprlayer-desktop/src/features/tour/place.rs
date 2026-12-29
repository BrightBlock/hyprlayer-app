use gpui::{Bounds, Pixels, Size, point, px, size};

use super::steps::Side;

const GAP: f32 = 10.0;
pub const MARGIN: f32 = 8.0;
pub const RING_MARGIN: f32 = 6.0;
pub const RING_OUTSET: f32 = 2.0;
const MIN_WIDTH: f32 = 220.0;
const MIN_HEIGHT: f32 = 120.0;
const CARET: f32 = 9.0;
const CARET_INSET: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub max_height: f32,
    pub side: Side,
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

fn available(a: &Rect, side: Side, view: (f32, f32)) -> (f32, f32) {
    let full_w = (view.0 - 2.0 * MARGIN).max(0.0);
    let full_h = (view.1 - 2.0 * MARGIN).max(0.0);
    match side {
        Side::Top => (full_w, (a.top - GAP - MARGIN).max(0.0)),
        Side::Bottom => (
            full_w,
            (view.1 - (a.top + a.height) - GAP - MARGIN).max(0.0),
        ),
        Side::Left => ((a.left - GAP - MARGIN).max(0.0), full_h),
        Side::Right => (
            (view.0 - (a.left + a.width) - GAP - MARGIN).max(0.0),
            full_h,
        ),
    }
}

fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.min(lo.max(hi)).max(lo)
}

pub fn ring_bounds(
    visible: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    view: Size<Pixels>,
    zoom: f32,
) -> Option<Bounds<Pixels>> {
    let outset = px(RING_OUTSET * zoom);
    let margin = px(RING_MARGIN * zoom);
    let grown = Bounds::new(
        point(visible.origin.x - outset, visible.origin.y - outset),
        size(
            visible.size.width + outset * 2.0,
            visible.size.height + outset * 2.0,
        ),
    );
    let safe = Bounds::new(
        point(margin, margin),
        size(
            (view.width - margin * 2.0).max(px(0.0)),
            (view.height - margin * 2.0).max(px(0.0)),
        ),
    );
    let clamped = grown.intersect(&clip).intersect(&safe);
    (clamped.size.width > px(2.0) && clamped.size.height > px(2.0)).then_some(clamped)
}

pub fn place_coach(
    anchor: Bounds<Pixels>,
    panel: Size<Pixels>,
    desired_width: f32,
    preferred: Side,
    view: Size<Pixels>,
) -> Placement {
    let a = rect(anchor);
    let panel = (f32::from(panel.width), f32::from(panel.height));
    let view = (f32::from(view.width), f32::from(view.height));
    let candidates = [
        preferred,
        preferred.opposite(),
        Side::Top,
        Side::Bottom,
        Side::Left,
        Side::Right,
    ];
    let min_w = MIN_WIDTH.min(desired_width);
    let side = candidates
        .into_iter()
        .find(|&s| {
            let (aw, ah) = available(&a, s, view);
            aw >= desired_width && ah >= panel.1
        })
        .or_else(|| {
            candidates.into_iter().find(|&s| {
                let (aw, ah) = available(&a, s, view);
                aw >= min_w && ah >= MIN_HEIGHT
            })
        })
        .unwrap_or_else(|| {
            candidates
                .into_iter()
                .max_by(|&s1, &s2| {
                    let score = |s| {
                        let (aw, ah) = available(&a, s, view);
                        aw.min(desired_width) * ah.min(panel.1.max(MIN_HEIGHT))
                    };
                    score(s1).total_cmp(&score(s2))
                })
                .unwrap_or(preferred)
        });
    let (avail_w, avail_h) = available(&a, side, view);
    let width = desired_width.min(avail_w).max(0.0);
    let max_height = avail_h.max(0.0);
    let used_h = panel.1.min(max_height);
    let cx = a.left + a.width / 2.0;
    let cy = a.top + a.height / 2.0;
    let (left, top, caret) = match side {
        Side::Top | Side::Bottom => {
            let left = clamp(cx - width / 2.0, MARGIN, view.0 - width - MARGIN);
            let top = if side == Side::Top {
                (a.top - GAP - used_h).max(MARGIN)
            } else {
                (a.top + a.height + GAP).min((view.1 - used_h - MARGIN).max(MARGIN))
            };
            let caret = clamp(
                cx - left - CARET / 2.0,
                CARET_INSET,
                width - CARET_INSET - CARET,
            );
            (left, top, caret)
        }
        Side::Left | Side::Right => {
            let top = clamp(cy - used_h / 2.0, MARGIN, view.1 - used_h - MARGIN);
            let left = if side == Side::Left {
                (a.left - GAP - width).max(MARGIN)
            } else {
                (a.left + a.width + GAP).min((view.0 - width - MARGIN).max(MARGIN))
            };
            let caret = clamp(
                cy - top - CARET / 2.0,
                CARET_INSET,
                used_h - CARET_INSET - CARET,
            );
            (left, top, caret)
        }
    };
    Placement {
        left,
        top,
        width,
        max_height,
        side,
        caret,
    }
}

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
