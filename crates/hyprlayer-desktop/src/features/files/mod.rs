//! A worktree's file and diff tabs (`FileViewerTab`, `DiffTab`), and the text editor the doc
//! editor shares.

pub(crate) mod diff;
pub(crate) mod editor;
mod viewer;

use gpui::{actions, App, Context, KeyBinding};

use crate::navigation::Navigation;
use crate::tabs::kinds;

actions!(files, [Save]);

pub const FILE: &str = "file";
pub const DIFF: &str = "diff";

pub fn register(cx: &mut App) {
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    // The Library saves its open doc wherever focus sits, as `setActiveFileSave` does.
    cx.bind_keys([
        KeyBinding::new(save, Save, Some(editor::CONTEXT)),
        KeyBinding::new(save, Save, Some("Library")),
    ]);
    kinds::register(FILE, viewer::Kind, cx);
    kinds::register(DIFF, diff::Kind, cx);
}

/// `view.toggleMarkdownPreview` for the focused pane's tab, wherever focus sits.
pub fn toggle_preview(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    if let Some(editor) = nav
        .active_view()
        .and_then(|view| view.downcast::<editor::TextEditor>().ok())
    {
        editor.update(cx, |e, cx| e.toggle_preview(cx));
    }
}

pub use crate::format::basename;

/// `renamedLabel`.
pub fn renamed_label(path: &str, old: Option<&str>, short: bool) -> String {
    let shown = |p| if short { basename(p) } else { p };
    match old {
        Some(old) => format!("{} → {}", shown(old), shown(path)),
        None => shown(path).to_string(),
    }
}

pub fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}
