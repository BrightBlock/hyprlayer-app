//! `chord.ts`, `resolve.ts` and `reserved.ts` for a prompt's shortcut: capture, display, and the
//! commands it would collide with. Spelling is core's `normalize_chord`, so the two never drift.

use std::collections::{HashMap, HashSet};

use gpui::Keystroke;
pub use hyprlayer_core::runtime::prompts::normalize_chord as normalize;

use crate::keymap::{COMMANDS, Command, When};

pub type Overrides = HashMap<String, Option<String>>;

const MODS: [&str; 5] = ["mod", "meta", "ctrl", "alt", "shift"];

/// GPUI reports shift+punctuation as the shifted character with shift cleared; the chord keeps
/// the unshifted key and the shift, as `SHIFTED_TOKENS` does.
fn shifted(key: &str) -> Option<&'static str> {
    Some(match key {
        "{" => "bracketleft",
        "}" => "bracketright",
        ":" => "semicolon",
        "\"" => "quote",
        "~" => "backquote",
        "_" => "minus",
        "+" => "equal",
        "|" => "backslash",
        "<" => "comma",
        ">" => "period",
        "?" => "slash",
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        _ => return None,
    })
}

fn punct(key: &str) -> Option<&'static str> {
    Some(match key {
        "," => "comma",
        "." => "period",
        "/" => "slash",
        "\\" => "backslash",
        "[" => "bracketleft",
        "]" => "bracketright",
        ";" => "semicolon",
        "'" => "quote",
        "`" => "backquote",
        "-" => "minus",
        "=" => "equal",
        " " => "space",
        _ => return None,
    })
}

/// `eventToChord`: `mod` is cmd on macOS and ctrl elsewhere; a bare modifier is no chord.
pub fn from_keystroke(k: &Keystroke, mac: bool) -> Option<String> {
    if k.is_modifier_key() || k.key.is_empty() {
        return None;
    }
    let m = &k.modifiers;
    let (token, shift) = match shifted(&k.key) {
        Some(token) => (token.to_string(), true),
        None => (
            punct(&k.key).map_or_else(|| k.key.to_lowercase(), str::to_string),
            m.shift,
        ),
    };
    let mods = [
        (if mac { m.platform } else { m.control }, "mod"),
        (
            if mac { m.control } else { m.platform },
            if mac { "ctrl" } else { "meta" },
        ),
        (m.alt, "alt"),
        (shift, "shift"),
    ];
    let parts: Vec<&str> = mods
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, name)| *name)
        .chain([token.as_str()])
        .collect();
    Some(parts.join("+"))
}

pub fn has_primary_modifier(chord: &str) -> bool {
    chord.split('+').any(|p| MODS.contains(&p) && p != "shift")
}

fn key_label(token: &str, mac: bool) -> String {
    let special = if mac {
        match token {
            "enter" => Some("↩"),
            "escape" => Some("⎋"),
            "tab" => Some("⇥"),
            "backspace" => Some("⌫"),
            "delete" => Some("⌦"),
            "space" => Some("Space"),
            "up" => Some("↑"),
            "down" => Some("↓"),
            "left" => Some("←"),
            "right" => Some("→"),
            "pageup" => Some("⇞"),
            "pagedown" => Some("⇟"),
            _ => None,
        }
    } else {
        match token {
            "enter" => Some("Enter"),
            "escape" => Some("Esc"),
            "tab" => Some("Tab"),
            "backspace" => Some("Backspace"),
            "delete" => Some("Delete"),
            "space" => Some("Space"),
            "up" => Some("Up"),
            "down" => Some("Down"),
            "left" => Some("Left"),
            "right" => Some("Right"),
            "pageup" => Some("PgUp"),
            "pagedown" => Some("PgDn"),
            _ => None,
        }
    };
    let symbol = match token {
        "comma" => Some(","),
        "period" => Some("."),
        "slash" => Some("/"),
        "backslash" => Some("\\"),
        "bracketleft" => Some("["),
        "bracketright" => Some("]"),
        "semicolon" => Some(";"),
        "quote" => Some("'"),
        "backquote" => Some("`"),
        "minus" => Some("-"),
        "equal" => Some("="),
        _ => None,
    };
    special
        .or(symbol)
        .map_or_else(|| token.to_uppercase(), str::to_string)
}

/// `formatChord`: glyphs run together on macOS, labels joined by `+` elsewhere.
pub fn format(chord: &str, mac: bool) -> String {
    let chord = normalize(chord);
    if chord.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = chord.split('+').collect();
    let (mods, key) = match parts.last() {
        Some(last) if !MODS.contains(last) => (&parts[..parts.len() - 1], Some(*last)),
        _ => (&parts[..], None),
    };
    let key = key.map(|k| key_label(k, mac));
    if mac {
        let glyphs: String = mods
            .iter()
            .map(|m| match *m {
                "mod" | "meta" => "⌘",
                "ctrl" => "⌃",
                "alt" => "⌥",
                "shift" => "⇧",
                _ => "",
            })
            .collect();
        format!("{glyphs}{}", key.unwrap_or_default())
    } else {
        mods.iter()
            .map(|m| {
                match *m {
                    "mod" | "ctrl" => "Ctrl",
                    "meta" => "Win",
                    "alt" => "Alt",
                    "shift" => "Shift",
                    _ => "",
                }
                .to_string()
            })
            .chain(key)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("+")
    }
}

fn default_chord(cmd: &Command, mac: bool) -> Option<String> {
    if mac { cmd.mac } else { cmd.other }.map(normalize)
}

fn alternates(overrides: &Overrides, cmd: &Command, mac: bool) -> Vec<String> {
    if overrides.contains_key(cmd.id) {
        return Vec::new();
    }
    let alts = if mac {
        cmd.alternates_mac
    } else {
        cmd.alternates_other
    };
    alts.iter().map(|a| normalize(a)).collect()
}

fn resolve(overrides: &Overrides, cmd: &Command, mac: bool) -> Option<String> {
    match overrides.get(cmd.id) {
        Some(over) => over.as_deref().map(normalize),
        None => default_chord(cmd, mac),
    }
}

/// `effectiveChord`; settings' overrides aren't bound to keys in this client yet.
pub fn effective(overrides: &Overrides, id: &str, mac: bool) -> Option<String> {
    COMMANDS
        .iter()
        .find(|c| c.id == id)
        .and_then(|c| resolve(overrides, c, mac))
}

/// `chordToCommand`'s keys: every chord a command claims, handled or not.
pub fn bound(overrides: &Overrides, reviewing: bool, mac: bool) -> HashSet<String> {
    COMMANDS
        .iter()
        .filter(|c| reviewing || c.when != When::Review)
        .flat_map(|c| {
            resolve(overrides, c, mac)
                .into_iter()
                .chain(alternates(overrides, c, mac))
        })
        .collect()
}

/// `conflictsFor`: the commands other than `self_id` that claim `chord`.
pub fn conflicts(
    chord: &str,
    self_id: &str,
    overrides: &Overrides,
    mac: bool,
) -> Vec<&'static Command> {
    let chord = normalize(chord);
    if chord.is_empty() {
        return Vec::new();
    }
    COMMANDS
        .iter()
        .filter(|c| {
            c.id != self_id
                && c.when != When::Review
                && (resolve(overrides, c, mac).as_deref() == Some(chord.as_str())
                    || alternates(overrides, c, mac).contains(&chord))
        })
        .collect()
}

pub fn is_reserved(chord: &str, mac: bool) -> bool {
    let reserved: &[&str] = if mac {
        &[
            "mod+q",
            "mod+h",
            "mod+m",
            "mod+space",
            "mod+tab",
            "mod+shift+q",
            "mod+shift+3",
            "mod+shift+4",
        ]
    } else {
        &[
            "mod+tab",
            "alt+f4",
            "alt+tab",
            "ctrl+alt+delete",
            "mod+shift+escape",
        ]
    };
    let chord = normalize(chord);
    !chord.is_empty() && reserved.iter().any(|r| normalize(r) == chord)
}
