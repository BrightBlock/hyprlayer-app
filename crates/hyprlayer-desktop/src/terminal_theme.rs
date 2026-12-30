//! The colours the server needs before a PTY paints: `xtermThemeFromCss` over the v4 tokens.

use gpui::Hsla;
use hyprlayer_models::{Rgb, TerminalTheme};
use hyprlayer_ui::theme::{Mode, Tokens};

fn hex(hex: u32) -> Rgb {
    Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn token(c: Hsla) -> Rgb {
    let c = c.to_rgb();
    let byte = |v: f32| (v * 255.0).round() as u8;
    Rgb(byte(c.r), byte(c.g), byte(c.b))
}

pub fn for_mode(mode: Mode) -> TerminalTheme {
    // The base CSS aliases magenta to accent, which both v4 modes override.
    let magenta = match mode {
        Mode::Dark => 0xd97757,
        Mode::Light => 0xc25e3d,
    };
    let t = Tokens::for_mode(mode);
    from_tokens(&t, hex(magenta), mode == Mode::Dark)
}

/// A named theme keeps the base's magenta-is-accent alias.
pub fn for_named(t: &Tokens) -> TerminalTheme {
    from_tokens(t, token(t.accent), true)
}

pub fn for_volt(mode: Mode, t: &Tokens) -> TerminalTheme {
    let ansi = match mode {
        Mode::Dark => [
            token(t.edge),
            token(t.bad),
            token(t.ok),
            token(t.warn),
            token(t.accent),
            hex(0xc084fc),
            token(t.info),
            token(t.ink),
            hex(0x737d88),
            token(t.bad_ink),
            hex(0x7be05e),
            hex(0xffd15c),
            token(t.accent_hover),
            hex(0xd5a8ff),
            hex(0x5de0e4),
            hex(0xffffff),
        ],
        Mode::Light => [
            token(t.ink),
            token(t.diff_del),
            token(t.ok),
            token(t.warn_ink),
            token(t.accent),
            hex(0x6b28c9),
            hex(0x08656e),
            token(t.ink_dim),
            token(t.ink_dim),
            hex(0xb80020),
            hex(0x1b662f),
            hex(0x785500),
            hex(0x1744b8),
            hex(0x5b21b6),
            hex(0x086058),
            token(t.ink_2),
        ],
    };
    TerminalTheme {
        foreground: token(t.ink),
        background: token(t.surface),
        cursor: token(t.accent),
        ansi,
        dark: mode == Mode::Dark,
    }
}

fn from_tokens(t: &Tokens, magenta: Rgb, dark: bool) -> TerminalTheme {
    TerminalTheme {
        foreground: token(t.ink),
        background: token(t.surface),
        cursor: token(t.accent),
        ansi: [
            hex(0x2e3436),
            token(t.bad),
            token(t.ok),
            token(t.warn),
            token(t.brand),
            magenta,
            token(t.brand_soft),
            token(t.ink),
            token(t.ink_dim),
            hex(0xef2929),
            hex(0x8ae234),
            hex(0xfce94f),
            hex(0x729fcf),
            hex(0xad7fa8),
            hex(0x34e2e2),
            hex(0xeeeeec),
        ],
        dark,
    }
}
