//! The machine-wide look (`hyprlayer:theme` and `hyprlayer:appearance` in the webview): eight theme
//! modes, zoom at 1.2^level, text size, the Interface and Code fonts and the terminal font size.

use gpui::Pixels;
use hyprlayer_core::omarchy::OmarchyTheme;
use hyprlayer_models::TerminalTheme;
use hyprlayer_ui::critter;
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::BASE_REM;
use hyprlayer_ui::theme::{Mode, Named, Tokens};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::navigation::drawer;
use crate::state::SidebarWidth;
use crate::{omarchy, terminal_theme};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Volt,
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
    pub const ALL: [Self; 9] = [
        Self::Volt,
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
            Self::Volt => "volt",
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
            Self::Volt => "Volt",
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
pub enum VoltTone {
    #[default]
    Auto,
    Light,
    Dark,
}

impl VoltTone {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Light, Self::Dark];

    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn resolve(self, os: Mode) -> Mode {
        match self {
            Self::Auto => os,
            Self::Light => Mode::Light,
            Self::Dark => Mode::Dark,
        }
    }
}

fn is_auto(tone: &VoltTone) -> bool {
    *tone == VoltTone::Auto
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CritterChoice {
    #[default]
    MatchTheme,
    Classic,
    SciFi,
    Ring,
}

impl CritterChoice {
    pub const ALL: [Self; 4] = [Self::MatchTheme, Self::Classic, Self::SciFi, Self::Ring];

    pub fn id(self) -> &'static str {
        match self {
            Self::MatchTheme => "match-theme",
            Self::Classic => "classic",
            Self::SciFi => "sci-fi",
            Self::Ring => "ring",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MatchTheme => "Match theme",
            Self::Classic => "Classic",
            Self::SciFi => "Sci-fi",
            Self::Ring => "Ring",
        }
    }
}

fn is_match_theme(choice: &CritterChoice) -> bool {
    *choice == CritterChoice::MatchTheme
}

pub fn critter_set(choice: CritterChoice, resolved_theme: &str) -> critter::Set {
    match choice {
        CritterChoice::MatchTheme => match resolved_theme {
            "volt" => critter::Set::Ring,
            _ => critter::Set::Classic,
        },
        CritterChoice::Classic => critter::Set::Classic,
        CritterChoice::SciFi => critter::Set::SciFi,
        CritterChoice::Ring => critter::Set::Ring,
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

#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub theme: ThemeMode,
    pub volt_tone: VoltTone,
    pub critters: CritterChoice,
    pub explicit: bool,
    pub zoom: u8,
    pub text_size: TextSize,
    pub sans_font: SansFont,
    pub mono_font: MonoFont,
    pub terminal_font_size: u8,
    /// The levels this window can show, one bit each: at the others the bars push their controls
    /// out of the window.
    pub fits: u16,
}

// WHY: older builds deserialize `theme` without a per-field fallback and discard the whole client
// state file on an unknown variant, so `Volt` writes `"system"` in `theme` and records an explicit
// choice in `theme_v2`, which older builds ignore.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct StoredAppearance {
    #[serde(deserialize_with = "or_default")]
    theme: ThemeMode,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "or_default"
    )]
    theme_v2: Option<ThemeMode>,
    #[serde(
        default,
        skip_serializing_if = "is_auto",
        deserialize_with = "or_default"
    )]
    volt_tone: VoltTone,
    #[serde(
        default,
        skip_serializing_if = "is_match_theme",
        deserialize_with = "or_default"
    )]
    critters: CritterChoice,
    explicit: bool,
    zoom: u8,
    #[serde(deserialize_with = "or_default")]
    text_size: TextSize,
    #[serde(deserialize_with = "or_default")]
    sans_font: SansFont,
    #[serde(deserialize_with = "or_default")]
    mono_font: MonoFont,
    terminal_font_size: u8,
}

impl Default for StoredAppearance {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Volt,
            theme_v2: None,
            volt_tone: VoltTone::Auto,
            critters: CritterChoice::MatchTheme,
            explicit: false,
            zoom: 0,
            text_size: TextSize::Default,
            sans_font: SansFont::Inter,
            mono_font: MonoFont::JetbrainsMono,
            terminal_font_size: TERMINAL_FONT_DEFAULT,
        }
    }
}

impl Serialize for Appearance {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let (theme, theme_v2) = match (self.theme, self.explicit, self.volt_tone) {
            (ThemeMode::Volt, false, _) => (ThemeMode::System, None),
            (ThemeMode::Volt, true, VoltTone::Auto) => (ThemeMode::System, Some(ThemeMode::Volt)),
            (ThemeMode::Volt, true, VoltTone::Light) => (ThemeMode::Light, Some(ThemeMode::Volt)),
            (ThemeMode::Volt, true, VoltTone::Dark) => (ThemeMode::Dark, Some(ThemeMode::Volt)),
            (other, _, _) => (other, None),
        };
        StoredAppearance {
            theme,
            theme_v2,
            volt_tone: self.volt_tone,
            critters: self.critters,
            explicit: self.explicit,
            zoom: self.zoom,
            text_size: self.text_size,
            sans_font: self.sans_font,
            mono_font: self.mono_font,
            terminal_font_size: self.terminal_font_size,
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Appearance {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let stored = StoredAppearance::deserialize(d)?;
        let theme = match (stored.theme_v2, stored.theme, stored.explicit) {
            (Some(t), _, _) => t,
            (None, ThemeMode::System | ThemeMode::Omarchy, false) => ThemeMode::Volt,
            (None, t, _) => t,
        };
        Ok(Self {
            theme,
            volt_tone: stored.volt_tone,
            critters: stored.critters,
            explicit: stored.explicit,
            zoom: stored.zoom,
            text_size: stored.text_size,
            sans_font: stored.sans_font,
            mono_font: stored.mono_font,
            terminal_font_size: stored.terminal_font_size,
            fits: all_levels(),
        })
    }
}

fn all_levels() -> u16 {
    (1 << (ZOOM_LEVELS + 1)) - 1
}

/// The title bar's narrowest fit, in CSS px.
const FIT_W: f32 = 540.0;
const FIT_H: f32 = 270.0;
/// The page width, in CSS px, that holds the status bar's always-shown items once it has dropped
/// everything it can.
const MIN_PAGE: f32 = 470.0;

/// The zoom levels at which a window `width` × `height` logical px holds the shell, one bit each.
/// Not a prefix: a higher level can fit where a lower one doesn't, once the sidebar becomes a drawer.
pub fn fitting_levels(width: f32, height: f32) -> u16 {
    (0..=ZOOM_LEVELS)
        .filter(|&l| {
            let (w, h) = (width / factor(l), height / factor(l));
            w >= FIT_W && h >= FIT_H && page_width(w) >= MIN_PAGE
        })
        .fold(0, |bits, l| bits | 1 << l)
}

/// The page a window `width` CSS px wide leaves beside the rail and the docked sidebar at its
/// widest. Between the compact and narrow breakpoints the sidebar docks at its narrow width, so a
/// wider window can leave a narrower page.
fn page_width(width: f32) -> f32 {
    let sidebar = match width {
        w if w < drawer::COMPACT => 0.0,
        w if w < drawer::NARROW => drawer::SIDEBAR_NARROW,
        _ => SidebarWidth::MAX,
    };
    width - drawer::RAIL - sidebar
}

fn factor(level: u8) -> f32 {
    1.2f32.powi(i32::from(level))
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Volt,
            volt_tone: VoltTone::Auto,
            critters: CritterChoice::MatchTheme,
            explicit: false,
            zoom: 0,
            text_size: TextSize::Default,
            sans_font: SansFont::Inter,
            mono_font: MonoFont::JetbrainsMono,
            terminal_font_size: TERMINAL_FONT_DEFAULT,
            fits: all_levels(),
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

    fn fits(&self, level: u8) -> bool {
        level == 0 || self.fits & 1 << level != 0
    }

    /// The level shown: the chosen one, or the nearest below it that the window holds.
    pub fn zoom_level(&self) -> u8 {
        (0..=self.zoom.min(ZOOM_LEVELS))
            .rev()
            .find(|&l| self.fits(l))
            .unwrap_or(0)
    }

    pub fn zoom_factor(&self) -> f32 {
        factor(self.zoom_level())
    }

    /// `nextZoom` and `prevZoom` from the level shown, to the next level the window holds.
    pub fn zoom_step(&self, up: bool) -> u8 {
        let level = self.zoom_level();
        match up {
            true => (level + 1..=ZOOM_LEVELS)
                .find(|&l| self.fits(l))
                .unwrap_or(level),
            false => (0..level).rev().find(|&l| self.fits(l)).unwrap_or(0),
        }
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

    pub fn set_volt_tone(&mut self, tone: VoltTone) {
        self.volt_tone = tone;
        if tone != VoltTone::Auto {
            self.theme = ThemeMode::Volt;
            self.explicit = true;
        }
    }

    pub fn follows_os(&self, omarchy_present: bool) -> bool {
        matches!(self.theme, ThemeMode::System)
            || (self.theme == ThemeMode::Volt && self.volt_tone == VoltTone::Auto)
            || (self.theme == ThemeMode::Omarchy && !omarchy_present)
    }
}

/// A resolved theme: what the window and the server's terminals paint with.
pub struct Look {
    pub mode: Mode,
    pub tokens: Tokens,
    pub terminal: TerminalTheme,
    /// The palette in use: a mode id, or `omarchy`.
    pub resolved: &'static str,
    pub critters: critter::Set,
}

/// `resolveTheme` plus `applyThemeClass`: `system`, and `omarchy` with no palette, follow the OS.
pub fn look(
    theme: ThemeMode,
    volt_tone: VoltTone,
    critters: CritterChoice,
    os: Mode,
    palette: Option<&OmarchyTheme>,
) -> Look {
    let v4 = |mode: Mode| {
        let resolved = match mode {
            Mode::Dark => "dark",
            Mode::Light => "light",
        };
        Look {
            mode,
            tokens: Tokens::for_mode(mode),
            terminal: terminal_theme::for_mode(mode),
            resolved,
            critters: critter_set(critters, resolved),
        }
    };
    let named = |named: Named, resolved| {
        let tokens = Tokens::derived(&named.palette(), false);
        Look {
            mode: Mode::Dark,
            terminal: terminal_theme::for_named(&tokens),
            tokens,
            resolved,
            critters: critter_set(critters, resolved),
        }
    };
    match theme {
        ThemeMode::Volt => {
            let mode = volt_tone.resolve(os);
            let tokens = Tokens::volt(mode);
            Look {
                mode,
                terminal: terminal_theme::for_volt(&tokens),
                tokens,
                resolved: "volt",
                critters: critter_set(critters, "volt"),
            }
        }
        ThemeMode::System => v4(os),
        ThemeMode::Dark => v4(Mode::Dark),
        ThemeMode::Light => v4(Mode::Light),
        ThemeMode::Omarchy => match palette {
            Some(t) => Look {
                mode: omarchy::mode(t),
                tokens: omarchy::tokens(t),
                terminal: omarchy::terminal(t),
                resolved: "omarchy",
                critters: critter_set(critters, "omarchy"),
            },
            None => v4(os),
        },
        ThemeMode::Claude => named(Named::Claude, "claude"),
        ThemeMode::Cobalt => named(Named::Cobalt, "cobalt"),
        ThemeMode::Matrix => named(Named::Matrix, "matrix"),
        ThemeMode::Solarized => named(Named::Solarized, "solarized"),
    }
}
