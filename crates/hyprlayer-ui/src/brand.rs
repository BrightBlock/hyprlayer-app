//! Vendor logos (`BrandMark.tsx`) and Hyprlayer's own mark (`Logo.tsx`): Lucide has none, so the
//! same paths ship as SVG data.

use std::time::Duration;

use gpui::{
    div, svg, Easing, Hsla, IntoElement, ParentElement as _, Rems, Styled as _,
    TimedTransformation, Transformation,
};

use crate::icon::{Glyph, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Claude,
    OpenAi,
    OpenCode,
    Ollama,
    GitHub,
    /// `HyprlayerMark`: three stacked layers, faded bottom to top.
    Hyprlayer,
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
            Self::GitHub => include_bytes!("../assets/brands/github.svg"),
            Self::Hyprlayer => include_bytes!("../assets/brands/hyprlayer.svg"),
        }
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn mark(brand: Brand, size: Size) -> Glyph {
    let glyph = Glyph::new(brand.svg(), size);
    match brand {
        Brand::OpenAi | Brand::OpenCode => glyph,
        Brand::Claude | Brand::Ollama | Brand::GitHub | Brand::Hyprlayer => glyph.unhinted(),
    }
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

/// `hl-layer-pulse`: 1.5s. The webview staggers the layers 0.16s; the window's timed transforms
/// share one clock, so these pulse together.
const PULSE: Duration = Duration::from_millis(1500);

/// `HyprlayerMark`. Animated, each layer pulses between half and all of its resting opacity.
pub fn hyprlayer_mark(size: Rems, color: Hsla, animated: bool) -> impl IntoElement {
    div()
        .relative()
        .flex_shrink_0()
        .size(size)
        .children(LAYERS.iter().map(move |&(data, base)| {
            let layer = svg()
                .data(data)
                .absolute()
                .inset_0()
                .size_full()
                .text_color(color.opacity(base));
            // The window pulses it, so a working mark never re-renders its view.
            match animated {
                false => layer,
                true => layer.with_timed_transformation(
                    TimedTransformation::new(PULSE)
                        .from(Transformation::default().with_alpha(0.5))
                        .to(Transformation::default())
                        .alternate()
                        .with_easing(Easing::EaseInOut),
                ),
            }
        }))
}
