//! Vendor logos (`BrandMark.tsx`): Lucide has none, so the same paths ship as SVG data.

use gpui::Styled as _;
use gpui_component::Icon;

use crate::icon::Size;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Claude,
    OpenAi,
    OpenCode,
    Ollama,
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
            Self::Hyprlayer => include_bytes!("../assets/brands/hyprlayer.svg"),
        }
    }
}

/// `HyprlayerMark`'s three layers, at Tauri's opacities.
pub fn hyprlayer_mark(size: gpui::Rems) -> Icon {
    Icon::default()
        .data(include_bytes!("../assets/brands/hyprlayer.svg"))
        .size(size)
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn mark(brand: Brand, size: Size) -> Icon {
    Icon::default().data(brand.svg()).size(size.px())
}
