//! Text the app copies. A driven or test client records it instead, so a check never writes the
//! user's clipboard.

use gpui::{App, ClipboardItem, Global};

#[derive(Default)]
struct Recorded(Vec<String>);

impl Global for Recorded {}

/// From now on every copy is recorded, not written.
pub fn record(cx: &mut App) {
    if !cx.has_global::<Recorded>() {
        cx.set_global(Recorded::default());
    }
}

pub fn write(text: String, cx: &mut App) {
    match cx.try_global::<Recorded>() {
        Some(_) => cx.global_mut::<Recorded>().0.push(text),
        None => cx.write_to_clipboard(ClipboardItem::new_string(text)),
    }
}

/// What was copied while recording, oldest first; `None` when copies reach the clipboard.
pub fn recorded(cx: &App) -> Option<&[String]> {
    cx.try_global::<Recorded>().map(|r| r.0.as_slice())
}
