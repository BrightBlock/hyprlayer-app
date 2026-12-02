//! `--elevation-*` from `src/index.css`, per mode.

use gpui::{hsla, point, px, App, BoxShadow};

use crate::theme::{mode, Mode};

fn shadow(y: f32, blur: f32, dark: f32, light: f32, cx: &App) -> Vec<BoxShadow> {
    let alpha = match mode(cx) {
        Mode::Dark => dark,
        Mode::Light => light,
    };
    vec![BoxShadow {
        color: hsla(0., 0., 0., alpha),
        offset: point(px(0.), px(y)),
        // CSS blur is 2 * sigma; GPUI's `blur_radius` is sigma.
        blur_radius: px(blur * 0.5),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// `shadow-sm`: 0 1px 2px.
pub fn sm(cx: &App) -> Vec<BoxShadow> {
    shadow(1., 2., 0.45, 0.07, cx)
}

/// `shadow-card`: 0 1px 3px.
pub fn card(cx: &App) -> Vec<BoxShadow> {
    shadow(1., 3., 0.45, 0.05, cx)
}

/// `shadow-pop`: 0 8px 20px.
pub fn pop(cx: &App) -> Vec<BoxShadow> {
    shadow(8., 20., 0.6, 0.12, cx)
}
