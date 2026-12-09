//! Status dots: a static filled circle or one that pulses on a synced animation clock.

use std::time::Duration;

use gpui::{
    bounce, div, ease_in_out, Animation, AnimationExt as _, AnyElement, Div, ElementId, Hsla,
    IntoElement as _, SharedString, Styled as _,
};

use crate::scale::zpx;

/// A static filled circle of diameter `size` (in `zpx`).
pub fn dot(color: Hsla, size: f32) -> Div {
    div().flex_none().size(zpx(size)).rounded_full().bg(color)
}

/// A filled circle that pulses opacity when `pulse` is true; `id` keys the animation.
pub fn pulsing(id: impl Into<SharedString>, size: f32, fill: Hsla, pulse: bool) -> AnyElement {
    let el = dot(fill, size);
    if !pulse {
        return el.into_any_element();
    }
    let pulse = Animation::new(Duration::from_secs(2))
        .repeat_synced()
        .with_easing(bounce(ease_in_out))
        .with_max_fps(30.0);
    el.with_animation(ElementId::Name(id.into()), pulse, |el, v| {
        el.opacity(1.0 - 0.5 * v)
    })
    .into_any_element()
}
