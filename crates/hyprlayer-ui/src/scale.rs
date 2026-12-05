//! Zoom (`view.zoom*`): `zpx` lengths are rems, so `Window::set_rem_size` scales them the way the
//! webview's page zoom scaled CSS pixels (ADR-0013).

use gpui::{rems, Pixels, Rems, Window};

/// The rem size at zoom 1, the browser's 16px.
pub const BASE_REM: f32 = 16.0;

/// A CSS-pixel length that follows the window's zoom.
pub fn zpx(v: f32) -> Rems {
    rems(v / BASE_REM)
}

/// The device pixels `window`'s layout gives a box `side` long. It rounds a midpoint toward zero,
/// which `f32::round` does not.
pub fn device_pixels(side: Pixels, window: &Window) -> f32 {
    (f32::from(window.pixel_snap(side)) * window.scale_factor())
        .round()
        .max(1.0)
}
