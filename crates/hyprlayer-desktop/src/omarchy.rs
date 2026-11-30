//! Follows the Omarchy desktop theme as the Tauri shell does: the same 2 s poll and key, with the
//! palette applied as `src/lib/theme.ts` and `index.css` apply it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{rgb, Hsla};
use hyprlayer_core::omarchy::{self, OmarchyMode, OmarchyStatus, OmarchyTheme};
use hyprlayer_models::{Rgb, TerminalTheme};
use hyprlayer_ui::theme::{Mode, Stages, Tokens};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use crate::io::Io;

const POLL: Duration = Duration::from_secs(2);
const HUES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

/// Linux reads `$XDG_STATE_HOME/omarchy/current` first; every platform falls back to the config dir.
pub fn current_dir() -> Option<PathBuf> {
    omarchy::current_dir(dirs::state_dir().as_deref(), dirs::config_dir().as_deref())
}

type Stat = Option<(Option<SystemTime>, u64)>;

fn key(dir: &Path) -> (Stat, Stat) {
    let stat = |p: PathBuf| {
        std::fs::metadata(p)
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
    };
    (
        stat(dir.join("theme.name")),
        stat(dir.join("theme").join("colors.toml")),
    )
}

/// `get_omarchy_theme` on `dir`: without `theme.name`, `current_dir` calls Omarchy uninstalled.
pub fn read(dir: &Path) -> OmarchyStatus {
    omarchy::status(dir.join("theme.name").is_file().then_some(dir))
}

/// A fresh status each time `theme.name` or `colors.toml` changes.
pub fn watch(dir: PathBuf, io: &Io) -> UnboundedReceiver<OmarchyStatus> {
    log::info!("watching Omarchy theme state at {}", dir.display());
    let (tx, rx) = unbounded_channel();
    io.handle().spawn(async move {
        let mut last = key(&dir);
        loop {
            tokio::time::sleep(POLL).await;
            let current = key(&dir);
            if current == last {
                continue;
            }
            last = current;
            if tx.send(read(&dir)).is_err() {
                return;
            }
        }
    });
    rx
}

struct Palette(HashMap<String, [u8; 3]>);

impl Palette {
    fn new(theme: &OmarchyTheme) -> Self {
        Self(
            theme
                .tokens
                .iter()
                .filter_map(|t| Some((t.name.clone(), omarchy::hex(&t.value)?)))
                .collect(),
        )
    }

    /// `omarchy::resolve` emits every name this asks for.
    fn get(&self, name: &str) -> [u8; 3] {
        self.0.get(name).copied().unwrap_or_default()
    }
}

/// `color-mix(in srgb, a p, b)`.
fn mix(a: [u8; 3], b: [u8; 3], p: f32) -> [u8; 3] {
    let channel = |i: usize| (a[i] as f32 * p + b[i] as f32 * (1.0 - p)).round() as u8;
    [channel(0), channel(1), channel(2)]
}

fn hsla(c: [u8; 3]) -> Hsla {
    rgb(u32::from_be_bytes([0, c[0], c[1], c[2]])).into()
}

pub fn mode(theme: &OmarchyTheme) -> Mode {
    match theme.mode {
        OmarchyMode::Dark => Mode::Dark,
        OmarchyMode::Light => Mode::Light,
    }
}

/// The palette's twelve tokens; the rest are `index.css`'s base derivations, or `html.light`'s
/// literals, since a light palette also sets that class.
pub fn tokens(theme: &OmarchyTheme) -> Tokens {
    let p = Palette::new(theme);
    let [surface, panel, panel_2, edge, ink, ink_dim, accent, accent_ink, ok, warn, brand, brand_soft] =
        [
            "surface",
            "panel",
            "panel-2",
            "edge",
            "ink",
            "ink-dim",
            "accent",
            "accent-ink",
            "ok",
            "warn",
            "brand",
            "brand-soft",
        ]
        .map(|name| p.get(&format!("--color-{name}")));
    let light = theme.mode == OmarchyMode::Light;
    let bad = if light {
        [0xef, 0x00, 0x28]
    } else {
        [0xef, 0x53, 0x50]
    };
    let [accent_hover, accent_soft, info, warn_ink, bad_ink] = if light {
        [
            [0, 0, 0],
            mix(accent, panel, 0.063),
            [0x20, 0x6e, 0xec],
            [0x7a, 0x5a, 0x00],
            [0xb8, 0x00, 0x20],
        ]
    } else {
        [
            mix(accent, panel, 0.90),
            mix(accent, panel, 0.15),
            brand,
            warn,
            bad,
        ]
    };
    Tokens {
        surface: hsla(surface),
        panel: hsla(panel),
        panel_2: hsla(panel_2),
        edge: hsla(edge),
        edge_2: hsla(mix(edge, panel, 0.68)),
        line_strong: hsla(edge),
        ink: hsla(ink),
        ink_2: hsla(mix(ink, ink_dim, 0.60)),
        ink_dim: hsla(ink_dim),
        ink_4: hsla(mix(ink_dim, panel, 0.725)),
        accent: hsla(accent),
        accent_hover: hsla(accent_hover),
        accent_ink: hsla(accent_ink),
        accent_soft: hsla(accent_soft),
        info: hsla(info),
        ok: hsla(ok),
        warn: hsla(warn),
        warn_ink: hsla(warn_ink),
        bad: hsla(bad),
        bad_ink: hsla(bad_ink),
        brand: hsla(brand),
        brand_soft: hsla(brand_soft),
        stages: if light {
            Stages::light()
        } else {
            Stages::dark()
        },
    }
}

/// `xtermThemeFromCss` with the palette's `--color-ansi-*` set inline.
pub fn terminal(theme: &OmarchyTheme) -> TerminalTheme {
    let p = Palette::new(theme);
    let c = |name: &str| {
        let [r, g, b] = p.get(&format!("--color-{name}"));
        Rgb(r, g, b)
    };
    let background = c("surface");
    TerminalTheme {
        foreground: c("ink"),
        background,
        cursor: c("accent"),
        ansi: std::array::from_fn(|i| {
            let bright = if i < 8 { "" } else { "bright-" };
            c(&format!("ansi-{bright}{}", HUES[i % 8]))
        }),
        // `isDarkBackground`: claude's OSC 11 split, not the palette's `mode`.
        dark: 0.2126 * background.0 as f32
            + 0.7152 * background.1 as f32
            + 0.0722 * background.2 as f32
            <= 127.5,
    }
}
