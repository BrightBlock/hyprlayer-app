//! Vendor logos (`BrandMark.tsx`): Lucide has none, so the same paths ship as SVG data. And
//! Hyprlayer's own mark (`Logo.tsx`).

use std::time::Duration;

use gpui::{
    bounce, div, ease_in_out, svg, Animation, AnimationExt as _, Hsla, IntoElement,
    ParentElement as _, Rems, Styled as _,
};
use gpui_component::Icon;

use crate::icon::Size;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Claude,
    OpenAi,
    OpenCode,
    Ollama,
}

impl Brand {
    /// `harnessBrand`.
    pub fn of_harness(key: &str) -> Self {
        match key {
            "codex" => Self::OpenAi,
            "opencode" => Self::OpenCode,
            "ollama" => Self::Ollama,
            _ => Self::Claude,
        }
    }

    fn svg(self) -> &'static [u8] {
        match self {
            Self::Claude => include_bytes!("../assets/brands/claude.svg"),
            Self::OpenAi => include_bytes!("../assets/brands/openai.svg"),
            Self::OpenCode => include_bytes!("../assets/brands/opencode.svg"),
            Self::Ollama => include_bytes!("../assets/brands/ollama.svg"),
        }
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn mark(brand: Brand, size: Size) -> Icon {
    Icon::default().data(brand.svg()).size(size.px())
}

/// `LAYERS`, bottom up: each layer's path and resting opacity.
const LAYERS: [(&[u8], f32); 3] = [
    (
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M16 26 4 20l12-6 12 6-12 6Z"/></svg>"#,
        0.35,
    ),
    (
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M16 22 4 16l12-6 12 6-12 6Z"/></svg>"#,
        0.6,
    ),
    (
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M16 18 4 12l12-6 12 6-12 6Z"/></svg>"#,
        1.,
    ),
];

/// `hl-layer-pulse`: 1.5s, each layer 0.16s behind the one below it.
const PULSE: Duration = Duration::from_millis(1500);
const STAGGER: f32 = 0.16 / 1.5;

/// `HyprlayerMark`. Animated, each layer pulses between half and all of its resting opacity.
pub fn hyprlayer_mark(size: Rems, color: Hsla, animated: bool) -> impl IntoElement {
    let layers = move |phase: Option<f32>| {
        div()
            .relative()
            .flex_shrink_0()
            .size(size)
            .children(LAYERS.iter().enumerate().map(|(i, &(data, base))| {
                let alpha = phase.map_or(base, |p| {
                    let swell = bounce(ease_in_out)((p - i as f32 * STAGGER).rem_euclid(1.));
                    base * (0.5 + 0.5 * swell)
                });
                svg()
                    .data(data)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .text_color(color.opacity(alpha))
            }))
    };
    match animated {
        false => layers(None).into_any_element(),
        true => layers(Some(0.))
            .with_animation(
                "hyprlayer-mark",
                Animation::new(PULSE).repeat(),
                move |_, p| layers(Some(p)),
            )
            .into_any_element(),
    }
}
