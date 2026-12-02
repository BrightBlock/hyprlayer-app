//! The faces `src/index.css` and the Settings font pickers name, embedded so no platform depends
//! on installed fonts.
//! `scripts/gpui-fonts.py` builds them from the upstream files behind Tauri's @fontsource packages.
//! Each family carries a `Hyprlayer` prefix so a system-installed face of the same name can't win.

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::App;

pub const SANS: &str = "Hyprlayer Inter";
pub const MONO: &str = "Hyprlayer JetBrains Mono";
pub const SERIF: &str = "Hyprlayer Instrument Serif";

pub(crate) const SERIF_M15: &str = "Hyprlayer Instrument Serif -15";

/// An Interface font. GPUI has no letter spacing, so a tracked token's face has its tracking
/// (per mille em) in its advances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sans {
    pub label: &'static str,
    pub family: &'static str,
    pub(crate) m20: &'static str,
    pub(crate) m10: &'static str,
}

/// A Code font: code, the terminal and the meta tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mono {
    pub label: &'static str,
    pub family: &'static str,
    pub(crate) p70: &'static str,
    pub(crate) p20: &'static str,
}

/// `SANS_FONTS`, in the Interface font picker's order; the first is the default.
pub const SANS_FAMILIES: [Sans; 3] = [
    Sans {
        label: "Inter",
        family: SANS,
        m20: "Hyprlayer Inter -20",
        m10: "Hyprlayer Inter -10",
    },
    Sans {
        label: "Geist",
        family: "Hyprlayer Geist",
        m20: "Hyprlayer Geist -20",
        m10: "Hyprlayer Geist -10",
    },
    Sans {
        label: "IBM Plex Sans",
        family: "Hyprlayer IBM Plex Sans",
        m20: "Hyprlayer IBM Plex Sans -20",
        m10: "Hyprlayer IBM Plex Sans -10",
    },
];

/// `MONO_FONTS`, in the Code font picker's order; the first is the default.
pub const MONO_FAMILIES: [Mono; 3] = [
    Mono {
        label: "JetBrains Mono",
        family: MONO,
        p70: "Hyprlayer JetBrains Mono +70",
        p20: "Hyprlayer JetBrains Mono +20",
    },
    Mono {
        label: "Geist Mono",
        family: "Hyprlayer Geist Mono",
        p70: "Hyprlayer Geist Mono +70",
        p20: "Hyprlayer Geist Mono +20",
    },
    Mono {
        label: "Fira Code",
        family: "Hyprlayer Fira Code",
        p70: "Hyprlayer Fira Code +70",
        p20: "Hyprlayer Fira Code +20",
    },
];

static SANS_PICK: AtomicUsize = AtomicUsize::new(0);
static MONO_PICK: AtomicUsize = AtomicUsize::new(0);

/// The Interface and Code font settings, by index. Process-wide, as `typed` has no `App`.
pub fn pick(sans: usize, mono: usize) {
    SANS_PICK.store(sans, Ordering::Relaxed);
    MONO_PICK.store(mono, Ordering::Relaxed);
}

pub fn sans() -> Sans {
    SANS_FAMILIES
        .get(SANS_PICK.load(Ordering::Relaxed))
        .copied()
        .unwrap_or(SANS_FAMILIES[0])
}

pub fn mono() -> Mono {
    MONO_FAMILIES
        .get(MONO_PICK.load(Ordering::Relaxed))
        .copied()
        .unwrap_or(MONO_FAMILIES[0])
}

macro_rules! faces {
    ($($file:literal),* $(,)?) => {
        [$(include_bytes!(concat!("../assets/fonts/", $file)).as_slice()),*]
    };
}

const FACES: [&[u8]; 38] = faces![
    "HyprlayerInter-Regular.ttf",
    "HyprlayerInter-Medium.ttf",
    "HyprlayerInter-SemiBold.ttf",
    "HyprlayerInter-Bold.ttf",
    "HyprlayerInter-Italic.ttf",
    "HyprlayerInterM20-Bold.ttf",
    "HyprlayerInterM10-Bold.ttf",
    "HyprlayerJetBrainsMono-Regular.ttf",
    "HyprlayerJetBrainsMono-Medium.ttf",
    "HyprlayerJetBrainsMono-SemiBold.ttf",
    "HyprlayerJetBrainsMono-Italic.ttf",
    "HyprlayerJetBrainsMonoP70-SemiBold.ttf",
    "HyprlayerJetBrainsMonoP20-SemiBold.ttf",
    "HyprlayerInstrumentSerif-Regular.ttf",
    "HyprlayerInstrumentSerif-Italic.ttf",
    "HyprlayerInstrumentSerifM15-Regular.ttf",
    "HyprlayerGeist-Regular.ttf",
    "HyprlayerGeist-Medium.ttf",
    "HyprlayerGeist-SemiBold.ttf",
    "HyprlayerGeist-Bold.ttf",
    "HyprlayerGeistM20-Bold.ttf",
    "HyprlayerGeistM10-Bold.ttf",
    "HyprlayerIBMPlexSans-Regular.ttf",
    "HyprlayerIBMPlexSans-Medium.ttf",
    "HyprlayerIBMPlexSans-SemiBold.ttf",
    "HyprlayerIBMPlexSans-Bold.ttf",
    "HyprlayerIBMPlexSansM20-Bold.ttf",
    "HyprlayerIBMPlexSansM10-Bold.ttf",
    "HyprlayerGeistMono-Regular.ttf",
    "HyprlayerGeistMono-Medium.ttf",
    "HyprlayerGeistMono-SemiBold.ttf",
    "HyprlayerGeistMonoP70-SemiBold.ttf",
    "HyprlayerGeistMonoP20-SemiBold.ttf",
    "HyprlayerFiraCode-Regular.ttf",
    "HyprlayerFiraCode-Medium.ttf",
    "HyprlayerFiraCode-SemiBold.ttf",
    "HyprlayerFiraCodeP70-SemiBold.ttf",
    "HyprlayerFiraCodeP20-SemiBold.ttf",
];

/// Registers every embedded face; call once, before the first window opens.
pub fn register(cx: &App) -> gpui::Result<()> {
    cx.text_system()
        .add_fonts(FACES.iter().map(|f| Cow::Borrowed(*f)).collect())
}
