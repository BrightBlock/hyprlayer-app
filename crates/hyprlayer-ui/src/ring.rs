//! A thin circular gauge: a dim full track and a bar that fills clockwise from the top.

use std::f32::consts::{PI, TAU};

use gpui::{
    canvas, point, px, Bounds, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled as _, Window,
};

use crate::scale::zpx;

const STEPS: usize = 72;

fn arc(centre: Point<Pixels>, radius: Pixels, fraction: f32, width: Pixels) -> PathBuilder {
    let mut path = PathBuilder::stroke(width);
    let steps = ((STEPS as f32 * fraction).ceil() as usize).max(1);
    for step in 0..=steps {
        let angle = -PI / 2.0 + TAU * fraction * step as f32 / steps as f32;
        let at = point(
            centre.x + radius * angle.cos(),
            centre.y + radius * angle.sin(),
        );
        if step == 0 {
            path.move_to(at);
        } else {
            path.line_to(at);
        }
    }
    path
}

/// A `size` square gauge, `fraction` (0 to 1) of the way round, `stroke` wide.
pub fn ring(size: f32, stroke: f32, fraction: f32, track: Hsla, bar: Hsla) -> impl IntoElement {
    let fraction = fraction.clamp(0.0, 1.0);
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let width = px(stroke) * (f32::from(bounds.size.width) / size.max(1.0));
            let radius = bounds.size.width / 2.0 - width / 2.0;
            let centre = bounds.center();
            if let Ok(path) = arc(centre, radius, 0.9999, width).build() {
                window.paint_path(path, track);
            }
            if fraction > 0.0 {
                if let Ok(path) = arc(centre, radius, fraction, width).build() {
                    window.paint_path(path, bar);
                }
            }
        },
    )
    .size(zpx(size))
}
