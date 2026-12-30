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

pub fn for_volt(t: &Tokens) -> TerminalTheme {
    let lift = |c: Hsla| {
        let (Rgb(r, g, b), Rgb(ir, ig, ib)) = (token(c), token(t.ink));
        let near = |c: u8, ink: u8| (f32::from(c) * 0.75 + f32::from(ink) * 0.25).round() as u8;
        Rgb(near(r, ir), near(g, ig), near(b, ib))
    };
    let [red, green, yellow, blue, magenta, cyan] =
        [t.bad, t.ok, t.warn, t.accent, t.brand, t.info].map(|c| (token(c), lift(c)));
    let light = t.is_light();
    TerminalTheme {
        foreground: token(t.ink),
        background: token(t.surface),
        cursor: token(t.accent),
        ansi: [
            token(if light { t.ink } else { t.edge }),
            red.0,
            green.0,
            yellow.0,
            blue.0,
            magenta.0,
            cyan.0,
            token(if light { t.ink_dim } else { t.ink }),
            token(t.ink_4),
            red.1,
            green.1,
            yellow.1,
            blue.1,
            magenta.1,
            cyan.1,
            token(t.ink),
        ],
        dark: !light,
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
