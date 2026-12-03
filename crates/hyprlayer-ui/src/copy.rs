//! Copy buttons write through the host's hook, so the desktop can record a copy instead of performing it.

use std::rc::Rc;

use gpui::{App, ClipboardItem, Global};

pub type CopyFn = dyn Fn(String, &mut App);

pub struct Copier(pub Rc<CopyFn>);

impl Global for Copier {}

/// To the clipboard, unless a `Copier` is installed.
pub fn copy(text: String, cx: &mut App) {
    match cx.try_global::<Copier>().map(|copier| copier.0.clone()) {
        Some(copier) => copier(text, cx),
        None => cx.write_to_clipboard(ClipboardItem::new_string(text)),
    }
}
