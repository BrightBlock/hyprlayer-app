//! The faces `src/index.css` names, embedded so no platform depends on installed fonts.
//! `scripts/gpui-fonts.py` builds them from the upstream files behind Tauri's @fontsource packages.
//! Each family carries a `Hyprlayer` prefix so a system-installed face of the same name can't win.

use std::borrow::Cow;

use gpui::App;

pub const SANS: &str = "Hyprlayer Inter";
pub const MONO: &str = "Hyprlayer JetBrains Mono";
pub const SERIF: &str = "Hyprlayer Instrument Serif";

// GPUI has no letter spacing, so a tracked token's face has its tracking (per mille em) in its advances.
pub(crate) const SANS_M20: &str = "Hyprlayer Inter -20";
pub(crate) const SANS_M10: &str = "Hyprlayer Inter -10";
pub(crate) const MONO_P70: &str = "Hyprlayer JetBrains Mono +70";
pub(crate) const MONO_P20: &str = "Hyprlayer JetBrains Mono +20";
pub(crate) const SERIF_M15: &str = "Hyprlayer Instrument Serif -15";

/// A registered family as a font picker offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Family {
    pub label: &'static str,
    pub family: &'static str,
}

/// The base families, for the Settings font pickers.
pub const FAMILIES: [Family; 3] = [
    Family {
        label: "Inter",
        family: SANS,
    },
    Family {
        label: "JetBrains Mono",
        family: MONO,
    },
    Family {
        label: "Instrument Serif",
        family: SERIF,
    },
];

macro_rules! faces {
    ($($file:literal),* $(,)?) => {
        [$(include_bytes!(concat!("../assets/fonts/", $file)).as_slice()),*]
    };
}

const FACES: [&[u8]; 14] = faces![
    "HyprlayerInter-Regular.ttf",
    "HyprlayerInter-Medium.ttf",
    "HyprlayerInter-SemiBold.ttf",
    "HyprlayerInter-Bold.ttf",
    "HyprlayerInterM20-Bold.ttf",
    "HyprlayerInterM10-Bold.ttf",
    "HyprlayerJetBrainsMono-Regular.ttf",
    "HyprlayerJetBrainsMono-Medium.ttf",
    "HyprlayerJetBrainsMono-SemiBold.ttf",
    "HyprlayerJetBrainsMonoP70-SemiBold.ttf",
    "HyprlayerJetBrainsMonoP20-SemiBold.ttf",
    "HyprlayerInstrumentSerif-Regular.ttf",
    "HyprlayerInstrumentSerif-Italic.ttf",
    "HyprlayerInstrumentSerifM15-Regular.ttf",
];

/// Registers every embedded face; call once, before the first window opens.
pub fn register(cx: &App) -> gpui::Result<()> {
    cx.text_system()
        .add_fonts(FACES.iter().map(|f| Cow::Borrowed(*f)).collect())
}
