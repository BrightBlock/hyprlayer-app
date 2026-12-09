//! `--elevation-*` from `src/index.css`, per mode.

use gpui::{hsla, point, App, BoxShadow};

use crate::theme::{mode, Mode};

fn shadow_for(mode: Mode, y: f32, blur: f32, dark: f32, light: f32) -> Vec<BoxShadow> {
    let alpha = match mode {
        Mode::Dark => dark,
        Mode::Light => light,
    };
    vec![BoxShadow {
        color: hsla(0., 0., 0., alpha),
        offset: point(gpui::px(0.), gpui::px(y)),
        // CSS blur is 2 * sigma; GPUI's `blur_radius` is sigma.
        blur_radius: gpui::px(blur * 0.5),
        spread_radius: gpui::px(0.),
        inset: false,
    }]
}

fn shadow(y: f32, blur: f32, dark: f32, light: f32, cx: &App) -> Vec<BoxShadow> {
    shadow_for(mode(cx), y, blur, dark, light)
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
    pop_for_mode(mode(cx))
}

/// `shadow-pop` for an explicit theme mode.
pub fn pop_for_mode(mode: Mode) -> Vec<BoxShadow> {
    shadow_for(mode, 8., 20., 0.6, 0.12)
}

/// Coach-mark card shadow: 20px GPUI sigma blur (40px CSS blur), offset (0, 8).
pub fn tour(cx: &App) -> Vec<BoxShadow> {
    shadow(8., 40., 0.6, 0.12, cx)
}
