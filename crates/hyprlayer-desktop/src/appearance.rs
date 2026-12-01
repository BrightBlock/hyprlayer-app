//! The machine-wide look (`hyprlayer:theme` and `hyprlayer:appearance` in the webview): eight theme
//! modes, zoom at 1.2^level, text size, the Interface and Code fonts and the terminal font size.

use gpui::Pixels;
use hyprlayer_core::omarchy::{OmarchyStatus, OmarchyTheme};
use hyprlayer_models::TerminalTheme;
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::BASE_REM;
use hyprlayer_ui::theme::{Mode, Named, Tokens};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{omarchy, terminal_theme};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Omarchy,
    Light,
    Claude,
    Dark,
    Solarized,
    Cobalt,
    Matrix,
}

impl ThemeMode {
    /// `THEMES`' order.
    pub const ALL: [Self; 8] = [
        Self::System,
        Self::Omarchy,
        Self::Light,
        Self::Claude,
        Self::Dark,
        Self::Solarized,
        Self::Cobalt,
        Self::Matrix,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Omarchy => "omarchy",
            Self::Light => "light",
            Self::Claude => "claude",
            Self::Dark => "dark",
            Self::Solarized => "solarized",
            Self::Cobalt => "cobalt",
            Self::Matrix => "matrix",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Omarchy => "Omarchy",
            Self::Light => "Light",
            Self::Claude => "Claude",
            Self::Dark => "Dark+",
            Self::Solarized => "Solarized Dark",
            Self::Cobalt => "Cobalt",
            Self::Matrix => "Matrix",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    Small,
    #[default]
    Default,
    Large,
    Larger,
}

impl TextSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::Larger];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Default => "Default",
            Self::Large => "Large",
            Self::Larger => "Larger",
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.9,
            Self::Default => 1.0,
            Self::Large => 1.12,
            Self::Larger => 1.25,
        }
    }
}

/// `SANS_FONTS`' ids, in `fonts::SANS_FAMILIES`' order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SansFont {
    #[default]
    Inter,
    Geist,
    IbmPlexSans,
}

impl SansFont {
    pub const ALL: [Self; 3] = [Self::Inter, Self::Geist, Self::IbmPlexSans];

    pub fn id(self) -> &'static str {
        match self {
            Self::Inter => "inter",
            Self::Geist => "geist",
            Self::IbmPlexSans => "ibm-plex-sans",
        }
    }

    pub fn face(self) -> fonts::Sans {
        fonts::SANS_FAMILIES[self as usize]
    }
}

/// `MONO_FONTS`' ids, in `fonts::MONO_FAMILIES`' order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MonoFont {
    #[default]
    JetbrainsMono,
    GeistMono,
    FiraCode,
}

impl MonoFont {
    pub const ALL: [Self; 3] = [Self::JetbrainsMono, Self::GeistMono, Self::FiraCode];

    pub fn id(self) -> &'static str {
        match self {
            Self::JetbrainsMono => "jetbrains-mono",
            Self::GeistMono => "geist-mono",
            Self::FiraCode => "fira-code",
        }
    }

    pub fn face(self) -> fonts::Mono {
        fonts::MONO_FAMILIES[self as usize]
    }
}

/// `merge`'s per-field fallback: an unknown font id keeps the default, not the whole file.
fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

/// VS Code's levels without the negative ones, which break alignment.
pub const ZOOM_LEVELS: u8 = 8;
pub const TERMINAL_FONT_MIN: u8 = 8;
pub const TERMINAL_FONT_MAX: u8 = 32;
pub const TERMINAL_FONT_DEFAULT: u8 = 12;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: ThemeMode,
    /// The user picked `theme`; until then a detected Omarchy palette takes over `system`.
    pub explicit: bool,
    pub zoom: u8,
    pub text_size: TextSize,
    #[serde(deserialize_with = "or_default")]
    pub sans_font: SansFont,
    #[serde(deserialize_with = "or_default")]
    pub mono_font: MonoFont,
    pub terminal_font_size: u8,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            explicit: false,
            zoom: 0,
            text_size: TextSize::Default,
            sans_font: SansFont::Inter,
            mono_font: MonoFont::JetbrainsMono,
            terminal_font_size: TERMINAL_FONT_DEFAULT,
        }
    }
}

impl Appearance {
    /// What a hand-edited or older file can hold, clamped.
    pub fn normalized(self) -> Self {
        Self {
            zoom: self.zoom.min(ZOOM_LEVELS),
            terminal_font_size: self
                .terminal_font_size
                .clamp(TERMINAL_FONT_MIN, TERMINAL_FONT_MAX),
            ..self
        }
    }

    pub fn zoom_factor(&self) -> f32 {
        1.2f32.powi(i32::from(self.zoom.min(ZOOM_LEVELS)))
    }

    /// `applyStyle`'s `--font-sans` and `--font-mono`: every type token and code face after it.
    pub fn apply_fonts(&self) {
        fonts::pick(self.sans_font as usize, self.mono_font as usize);
    }

    pub fn rem_size(&self) -> Pixels {
        gpui::px(BASE_REM * self.zoom_factor())
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
        self.explicit = true;
    }

    /// `refreshOmarchyTheme`'s mode moves; the caller keeps the palette.
    pub fn follow_omarchy(&mut self, status: &OmarchyStatus) {
        if self.explicit {
            return;
        }
        self.theme = match (status.installed, &status.theme, self.theme) {
            (false, _, ThemeMode::Omarchy) => ThemeMode::System,
            (true, Some(_), ThemeMode::System) => ThemeMode::Omarchy,
            (_, _, theme) => theme,
        };
    }
}

/// A resolved theme: what the window and the server's terminals paint with.
pub struct Look {
    pub mode: Mode,
    pub tokens: Tokens,
    pub terminal: TerminalTheme,
    /// The palette in use: a mode id, or `omarchy`.
    pub resolved: &'static str,
}

/// `resolveTheme` plus `applyThemeClass`: `system`, and `omarchy` with no palette, follow the OS.
pub fn look(theme: ThemeMode, os: Mode, palette: Option<&OmarchyTheme>) -> Look {
    let v4 = |mode: Mode| Look {
        mode,
        tokens: Tokens::for_mode(mode),
        terminal: terminal_theme::for_mode(mode),
        resolved: match mode {
            Mode::Dark => "dark",
            Mode::Light => "light",
        },
    };
    let named = |named: Named, resolved| {
        let tokens = Tokens::derived(&named.palette(), false);
        Look {
            mode: Mode::Dark,
            terminal: terminal_theme::for_named(&tokens),
            tokens,
            resolved,
        }
    };
    match theme {
        ThemeMode::System => v4(os),
        ThemeMode::Dark => v4(Mode::Dark),
        ThemeMode::Light => v4(Mode::Light),
        ThemeMode::Omarchy => match palette {
            Some(t) => Look {
                mode: omarchy::mode(t),
                tokens: omarchy::tokens(t),
                terminal: omarchy::terminal(t),
                resolved: "omarchy",
            },
            None => v4(os),
        },
        ThemeMode::Claude => named(Named::Claude, "claude"),
        ThemeMode::Cobalt => named(Named::Cobalt, "cobalt"),
        ThemeMode::Matrix => named(Named::Matrix, "matrix"),
        ThemeMode::Solarized => named(Named::Solarized, "solarized"),
    }
}

/// `nextZoom` and `prevZoom` on levels.
pub fn zoom_step(level: u8, up: bool) -> u8 {
    if up {
        (level + 1).min(ZOOM_LEVELS)
    } else {
        level.saturating_sub(1)
    }
}
