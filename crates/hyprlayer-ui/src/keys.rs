use std::time::{Duration, Instant};

use gpui::{App, Global, InputPreference, KeyUpEvent, Keystroke, KeystrokeEvent};

// WHY: a dialog can miss the release, so a key counts as held for the longest common repeat delay.
const FIRST_REPEAT: Duration = Duration::from_millis(1100);
// WHY: X11 repeats a key as release and press, and GPUI joins only the pairs that arrive together.
const BOUNCE: Duration = Duration::from_millis(40);
const PAUSE: Duration = Duration::from_secs(1);

struct Press {
    key: Keystroke,
    at: Instant,
    up: Option<Instant>,
    repeats: bool,
    spent: bool,
}

struct Typing {
    at: Instant,
    after: Option<String>,
}

struct Keys {
    page: &'static str,
    os_repeats: fn() -> Option<bool>,
    press: Option<Press>,
    count: u64,
    typing: Option<Typing>,
}

impl Global for Keys {}

fn is_typing(key: &Keystroke, preference: InputPreference) -> bool {
    let command = key.modifiers.control || key.modifiers.platform;
    match key.key.as_str() {
        "enter" | "tab" | "escape" => false,
        "backspace" => !command,
        _ => key.key_char.is_some() && (!command || preference == InputPreference::CharacterInput),
    }
}

impl Keys {
    fn takes(&mut self, event: &KeystrokeEvent, now: Instant) -> bool {
        let key = &event.keystroke;
        if key.key.is_empty() || key.is_modifier_key() {
            return false;
        }
        let last = self
            .press
            .take()
            .filter(|p| p.key.key == key.key && p.key.modifiers == key.modifiers);
        let repeats = (self.os_repeats)().unwrap_or_else(|| {
            last.as_ref().is_some_and(|p| match p.up {
                Some(up) => now.duration_since(up) < BOUNCE,
                None => now.duration_since(p.at) < FIRST_REPEAT,
            })
        });
        self.count += 1;
        let spent = repeats && last.is_some_and(|p| p.spent);
        self.press = Some(Press {
            key: key.clone(),
            at: now,
            up: None,
            repeats,
            spent,
        });
        spent || self.strays(event, now)
    }

    fn strays(&mut self, event: &KeystrokeEvent, now: Instant) -> bool {
        let within = |name| event.context_stack.iter().any(|c| c.contains(name));
        let running = self
            .typing
            .take()
            .filter(|t| now.duration_since(t.at) < PAUSE);
        if !is_typing(&event.keystroke, event.input_preference) {
            return false;
        }
        let boxed = within("Input");
        let strays = !boxed
            && within(self.page)
            && running.is_some_and(|t| t.after.as_ref() != Some(&event.keystroke.key));
        self.typing = (boxed || strays).then_some(Typing {
            at: now,
            after: None,
        });
        strays
    }
}

pub fn init(page: &'static str, os_repeats: fn() -> Option<bool>, cx: &mut App) {
    cx.set_global(Keys {
        page,
        os_repeats,
        press: None,
        count: 0,
        typing: None,
    });
    cx.intercept_keystrokes(|event, window, cx| {
        let now = cx.background_executor().now();
        if cx.global_mut::<Keys>().takes(event, now) {
            window.prevent_default();
            cx.stop_propagation();
        }
    })
    .detach();
}

fn with(cx: &mut App, change: impl FnOnce(&mut Keys, Instant)) {
    let now = cx.background_executor().now();
    if cx.has_global::<Keys>() {
        change(cx.global_mut::<Keys>(), now);
    }
}

pub fn repeating(cx: &App) -> bool {
    cx.try_global::<Keys>()
        .and_then(|k| k.press.as_ref())
        .is_some_and(|p| p.repeats)
}

pub fn count(cx: &App) -> u64 {
    cx.try_global::<Keys>().map_or(0, |k| k.count)
}

pub fn spend(cx: &mut App) {
    with(cx, |keys, _| {
        if let Some(press) = &mut keys.press {
            press.spent = true;
        }
    });
}

pub fn once(cx: &mut App) -> bool {
    let first = !repeating(cx);
    spend(cx);
    first
}

pub fn released(event: &KeyUpEvent, cx: &mut App) {
    with(cx, |keys, now| {
        if let Some(press) = keys
            .press
            .as_mut()
            .filter(|p| p.key.key == event.keystroke.key)
        {
            press.up = Some(now);
        }
    });
}

pub fn forget(cx: &mut App) {
    with(cx, |keys, _| keys.press = None);
}

pub fn hold_typing(cx: &mut App) {
    with(cx, |keys, now| {
        keys.typing = Some(Typing {
            at: now,
            after: keys.press.as_ref().map(|p| p.key.key.clone()),
        });
    });
}

pub fn end_typing(cx: &mut App) {
    with(cx, |keys, _| keys.typing = None);
}
