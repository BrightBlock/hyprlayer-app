//! Follows the Omarchy desktop theme via a 2 s poll on `theme.name` and `colors.toml`, with the
//! palette applied as `src/lib/theme.ts` and `index.css` apply it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hyprlayer_core::omarchy::{self, OmarchyMode, OmarchyStatus, OmarchyTheme};
use hyprlayer_models::{Rgb, TerminalTheme};
use hyprlayer_ui::theme::{self, Mode, Tokens};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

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

pub fn mode(theme: &OmarchyTheme) -> Mode {
    match theme.mode {
        OmarchyMode::Dark => Mode::Dark,
        OmarchyMode::Light => Mode::Light,
    }
}

/// The palette's tokens over the base palette's `bad`; its stage tones and handoff colour the
/// knowledge graph's doc types as `typeColor` reads them.
pub fn tokens(theme: &OmarchyTheme) -> Tokens {
    let p = Palette::new(theme);
    let [
        surface,
        panel,
        panel_2,
        edge,
        ink,
        ink_dim,
        accent,
        accent_ink,
        ok,
        warn,
        brand,
        brand_soft,
    ] = [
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
    let palette = theme::Palette {
        surface,
        panel,
        panel_2,
        edge,
        ink,
        ink_dim,
        accent,
        accent_ink,
        ok,
        warn,
        bad: [0xef, 0x53, 0x50],
        brand,
        brand_soft,
        nebula: ["bg-0", "bg-1", "1", "2", "3", "4", "5"]
            .map(|n| p.get(&format!("--color-nebula-{n}"))),
    };
    let tone = |name: &str| rgb(p.get(&format!("--color-{name}")));
    let derived = Tokens::derived(&palette, theme.mode == OmarchyMode::Light);
    Tokens {
        handoff: tone("handoff"),
        stages: theme::Stages {
            research: tone("research"),
            plan: tone("plan"),
            implement: tone("implement"),
            validate: tone("validate"),
            handoff: tone("handoff"),
            commit: tone("commit"),
            ship: tone("ship"),
            revise: tone("revise"),
            working: tone("working"),
        },
        ..derived
    }
}

fn rgb([r, g, b]: [u8; 3]) -> gpui::Hsla {
    gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()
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
