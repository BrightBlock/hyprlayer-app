//! The blank-state art, the Hyprlayer mark and the tour's caret, served beside the bundled icons.

use std::borrow::Cow;

use gpui::{
    div, linear_color_stop, linear_gradient, relative, svg, AssetSource, Div, Hsla,
    ParentElement as _, Rgba, SharedString, Styled as _,
};

use crate::theme::Tokens;
use crate::track::tracked;

pub const FIRST_RUN: &str = "art/first-run.svg";
pub const SESSION: &str = "art/session.svg";
pub const LIBRARY: &str = "art/library.svg";
/// Three layers at their own opacity, tinted by the caller's text colour.
pub const MARK: &str = "brand/mark.svg";
pub const CARET_FILL: &str = "tour/caret-fill.svg";
/// The caret's two outer edges, by the side of its anchor the coach mark took.
pub const CARET_TOP: &str = "tour/caret-top.svg";
pub const CARET_BOTTOM: &str = "tour/caret-bottom.svg";
pub const CARET_LEFT: &str = "tour/caret-left.svg";
pub const CARET_RIGHT: &str = "tour/caret-right.svg";

const FILES: &[(&str, &[u8])] = &[
    (
        FIRST_RUN,
        include_bytes!("../../../src/assets/art/first-run.svg"),
    ),
    (
        SESSION,
        include_bytes!("../../../src/assets/art/session.svg"),
    ),
    (
        LIBRARY,
        include_bytes!("../../../src/assets/art/library.svg"),
    ),
    (MARK, include_bytes!("../assets/mark.svg")),
    (CARET_FILL, include_bytes!("../assets/caret-fill.svg")),
    (CARET_TOP, include_bytes!("../assets/caret-top.svg")),
    (CARET_BOTTOM, include_bytes!("../assets/caret-bottom.svg")),
    (CARET_LEFT, include_bytes!("../assets/caret-left.svg")),
    (CARET_RIGHT, include_bytes!("../assets/caret-right.svg")),
];

/// The asset source the app runs with: these files, then the icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        match FILES.iter().find(|(p, _)| *p == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => crate::icon::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let ours = FILES
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p));
        Ok(crate::icon::Assets
            .list(path)?
            .into_iter()
            .chain(ours)
            .collect())
    }
}

/// `color-mix(in srgb, a p%, b)`.
fn mix(a: Hsla, b: Hsla, p: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let m = |x: f32, y: f32| x * p + y * (1.0 - p);
    Rgba {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: 1.0,
    }
    .into()
}

/// `BlankArt fade="pane"`: the art tinted toward the surface, under a left-to-right fade.
pub fn blank_art(id: &'static str, path: &'static str, t: Tokens) -> Div {
    // GPUI gradients take two stops, so the pane fade's three are three bands.
    let band = |left: f32, width: f32, from: Hsla, to: Hsla| {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(left))
            .w(relative(width))
            .bg(linear_gradient(
                90.0,
                linear_color_stop(from, 0.0),
                linear_color_stop(to, 1.0),
            ))
    };
    let (solid, faded, clear) = (t.surface, t.surface.opacity(0.72), t.surface.opacity(0.0));
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(tracked(
            id,
            div()
                .absolute()
                .left_0()
                .bottom_0()
                .w_full()
                .aspect_ratio(1440.0 / 940.0)
                .child(
                    svg()
                        .size_full()
                        .path(path)
                        .text_color(mix(t.ink, t.surface, 0.88)),
                ),
        ))
        .child(band(0.0, 0.12, solid, solid))
        .child(band(0.12, 0.34, solid, faded))
        .child(band(0.46, 0.32, faded, clear))
}
