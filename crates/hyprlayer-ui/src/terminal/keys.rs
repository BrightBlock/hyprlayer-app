//! GPUI input as the bytes a program reads, through ghostty's encoders and the terminal's modes.

use std::cell::RefCell;

use ghostty_vt::ffi::{self, GhosttyKey};
use ghostty_vt::{KeyEncoder, KeyEvent, MouseEncoder, MouseEvent, Terminal};
use gpui::{Keystroke, Modifiers, MouseButton};

/// Kitty's "report all keys as escape codes": printable keys then go through the encoder too.
const KITTY_REPORT_ALL: u8 = 8;

fn letter(c: char) -> GhosttyKey {
    ffi::GhosttyKey_GHOSTTY_KEY_A + (c as GhosttyKey - 'a' as GhosttyKey)
}

fn key_code(key: &str) -> Option<GhosttyKey> {
    use ffi::*;
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next()) {
        return Some(match c {
            'a'..='z' => letter(c),
            '0'..='9' => GhosttyKey_GHOSTTY_KEY_DIGIT_0 + (c as GhosttyKey - '0' as GhosttyKey),
            '`' => GhosttyKey_GHOSTTY_KEY_BACKQUOTE,
            '\\' => GhosttyKey_GHOSTTY_KEY_BACKSLASH,
            '[' => GhosttyKey_GHOSTTY_KEY_BRACKET_LEFT,
            ']' => GhosttyKey_GHOSTTY_KEY_BRACKET_RIGHT,
            ',' => GhosttyKey_GHOSTTY_KEY_COMMA,
            '=' => GhosttyKey_GHOSTTY_KEY_EQUAL,
            '-' => GhosttyKey_GHOSTTY_KEY_MINUS,
            '.' => GhosttyKey_GHOSTTY_KEY_PERIOD,
            '\'' => GhosttyKey_GHOSTTY_KEY_QUOTE,
            ';' => GhosttyKey_GHOSTTY_KEY_SEMICOLON,
            '/' => GhosttyKey_GHOSTTY_KEY_SLASH,
            ' ' => GhosttyKey_GHOSTTY_KEY_SPACE,
            _ => return None,
        });
    }
    if let Some(n) = key
        .strip_prefix('f')
        .and_then(|n| n.parse::<GhosttyKey>().ok())
    {
        return (1..=24)
            .contains(&n)
            .then(|| GhosttyKey_GHOSTTY_KEY_F1 + n - 1);
    }
    Some(match key {
        "enter" => GhosttyKey_GHOSTTY_KEY_ENTER,
        "tab" => GhosttyKey_GHOSTTY_KEY_TAB,
        "escape" => GhosttyKey_GHOSTTY_KEY_ESCAPE,
        "backspace" => GhosttyKey_GHOSTTY_KEY_BACKSPACE,
        "delete" => GhosttyKey_GHOSTTY_KEY_DELETE,
        "insert" => GhosttyKey_GHOSTTY_KEY_INSERT,
        "home" => GhosttyKey_GHOSTTY_KEY_HOME,
        "end" => GhosttyKey_GHOSTTY_KEY_END,
        "pageup" => GhosttyKey_GHOSTTY_KEY_PAGE_UP,
        "pagedown" => GhosttyKey_GHOSTTY_KEY_PAGE_DOWN,
        "up" => GhosttyKey_GHOSTTY_KEY_ARROW_UP,
        "down" => GhosttyKey_GHOSTTY_KEY_ARROW_DOWN,
        "left" => GhosttyKey_GHOSTTY_KEY_ARROW_LEFT,
        "right" => GhosttyKey_GHOSTTY_KEY_ARROW_RIGHT,
        "space" => GhosttyKey_GHOSTTY_KEY_SPACE,
        _ => return None,
    })
}

fn mods(m: &Modifiers) -> u16 {
    [
        (m.shift, ffi::GHOSTTY_MODS_SHIFT),
        (m.control, ffi::GHOSTTY_MODS_CTRL),
        (m.alt, ffi::GHOSTTY_MODS_ALT),
        (m.platform, ffi::GHOSTTY_MODS_SUPER),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .fold(0, |out, (_, bit)| out | bit as u16)
}

/// Whether the platform's text input should deliver this key instead: plain typing, so IME
/// composes it, unless the program asked for every key as an escape code.
pub fn types_text(t: &Terminal, k: &Keystroke) -> bool {
    let m = &k.modifiers;
    let chorded = m.control || m.platform || (m.alt && cfg!(not(target_os = "macos")));
    let report_all = t.kitty_keyboard_flags().unwrap_or(0) & KITTY_REPORT_ALL != 0;
    !chorded
        && !report_all
        && k.key_char
            .as_deref()
            .is_some_and(|c| !c.is_empty() && !c.chars().any(char::is_control))
}

/// The key's text, which ghostty needs for Ctrl chords too (modifyOtherKeys, C0 bytes); platforms
/// send none with Ctrl held, so it comes from the key.
fn key_text(k: &Keystroke) -> Option<String> {
    let typed = k
        .key_char
        .as_deref()
        .filter(|c| !c.is_empty() && !c.chars().any(char::is_control));
    if let Some(text) = typed {
        return Some(text.to_string());
    }
    let mut chars = k.key.chars();
    let c = chars
        .next()
        .filter(|c| k.modifiers.control && !c.is_control())?;
    chars.next().is_none().then(|| {
        if k.modifiers.shift {
            c.to_uppercase().collect()
        } else {
            c.to_string()
        }
    })
}

struct KeyScratch {
    event: KeyEvent,
    encoder: KeyEncoder,
}

/// A key press as the program wants it, or `None` for a key the terminal has no encoding for.
pub fn encode_key(t: &Terminal, k: &Keystroke, repeat: bool) -> Option<Vec<u8>> {
    let code = key_code(&k.key)?;
    thread_local! {
        static SCRATCH: RefCell<Option<KeyScratch>> = const { RefCell::new(None) };
    }
    SCRATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        let scratch = match slot.as_mut() {
            Some(s) => s,
            None => slot.insert(KeyScratch {
                event: KeyEvent::new().ok()?,
                encoder: KeyEncoder::new().ok()?,
            }),
        };
        let event = &mut scratch.event;
        event.set_action(if repeat {
            ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_REPEAT
        } else {
            ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_PRESS
        });
        event.set_key(code);
        event.set_mods(mods(&k.modifiers));
        let unshifted = k
            .key
            .chars()
            .next()
            .filter(|_| k.key.chars().count() == 1)
            .map_or(0, |c| c as u32);
        event.set_unshifted_codepoint(unshifted);
        match key_text(k) {
            Some(text) => {
                event.set_utf8(&text);
                let consumed = if k.modifiers.shift && text != k.key {
                    ffi::GHOSTTY_MODS_SHIFT as u16
                } else {
                    0
                };
                event.set_consumed_mods(consumed);
            }
            None => {
                event.set_utf8("");
                event.set_consumed_mods(0);
            }
        }
        scratch.encoder.set_from_terminal(t);
        let bytes = scratch.encoder.encode(event).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// A pointer event as the program's mouse mode reports it; `None` when it reports none.
#[expect(clippy::too_many_arguments)]
pub fn encode_mouse(
    t: &Terminal,
    action: MouseAction,
    button: Option<MouseButton>,
    wheel: Option<bool>,
    modifiers: &Modifiers,
    at: (f32, f32),
    screen: (u32, u32),
    cell: (u32, u32),
) -> Option<Vec<u8>> {
    thread_local! {
        static EVENT: RefCell<Option<MouseEvent>> = const { RefCell::new(None) };
    }
    EVENT.with(|cell_slot| {
        let mut slot = cell_slot.borrow_mut();
        let event = match slot.as_mut() {
            Some(e) => e,
            None => slot.insert(MouseEvent::new().ok()?),
        };
        event.set_action(match action {
            MouseAction::Press => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_PRESS,
            MouseAction::Release => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseAction::Motion => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_MOTION,
        });
        let code = match (wheel, button) {
            (Some(true), _) => Some(ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FOUR),
            (Some(false), _) => Some(ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FIVE),
            (None, Some(MouseButton::Left)) => {
                Some(ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_LEFT)
            }
            (None, Some(MouseButton::Right)) => {
                Some(ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_RIGHT)
            }
            (None, Some(MouseButton::Middle)) => {
                Some(ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_MIDDLE)
            }
            _ => None,
        };
        match code {
            Some(code) => event.set_button(code),
            None => event.clear_button(),
        }
        event.set_mods(mods(modifiers));
        event.set_position(at.0, at.1);
        // Fresh per call: ghostty's MouseEncoder retains `last_cell` across calls.
        let mut encoder = MouseEncoder::new().ok()?;
        encoder.set_from_terminal(t);
        encoder.set_size(screen.0, screen.1, cell.0, cell.1);
        let bytes = encoder.encode(event).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    })
}

/// Pasted text as the program takes it: bracketed when it asked, with every ESC dropped, since
/// stripping only whole end markers lets `\e[20\e[201~1~` rebuild one.
pub fn paste(t: &Terminal, text: &str) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if t.mode_get(ghostty_vt::MODE_BRACKETED_PASTE)
        .unwrap_or(false)
    {
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// Whether `Keyboard.ts`'s `evaluateKeyboardEvent` turns the key into input, so the app's
/// keymap never sees it.
pub fn xterm_takes(k: &Keystroke) -> bool {
    let (m, key) = (&k.modifiers, k.key.as_str());
    if m.platform {
        return false;
    }
    let named = matches!(
        key,
        "escape"
            | "tab"
            | "enter"
            | "backspace"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "insert"
            | "delete"
    ) || key
        .strip_prefix('f')
        .is_some_and(|n| n.parse::<u8>().is_ok());
    let control = m.control
        && !m.shift
        && !m.alt
        && (matches!(
            key,
            "space" | "3" | "4" | "5" | "6" | "7" | "8" | "[" | "\\" | "]"
        ) || (key.len() == 1 && key.as_bytes()[0].is_ascii_lowercase()));
    // Option composes text on macOS; elsewhere Alt sends ESC and the key.
    let alt = m.alt && !cfg!(target_os = "macos");
    named || control || alt
}
