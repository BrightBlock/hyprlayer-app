//! A worktree's file and diff tabs (`FileViewerTab`, `DiffTab`), and the text editor the doc
//! editor shares.

pub(crate) mod diff;
pub(crate) mod editor;
mod viewer;

use std::future::Future;
use std::sync::Arc;

use gpui::{actions, App, Context, KeyBinding, Window};
use hyprlayer_client::client::RpcClient;

use crate::error::UiError;
use crate::navigation::{Navigation, ShellServices};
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

/// Runs `call`'s future on the io thread with the live client, then `done` on the foreground.
pub fn rpc<E: 'static, T, Err, Fut>(
    this: &mut E,
    services: &ShellServices,
    call: impl FnOnce(Arc<RpcClient>) -> Fut,
    done: impl FnOnce(&mut E, Result<T, UiError>, &mut Window, &mut Context<E>) + 'static,
    window: &mut Window,
    cx: &mut Context<E>,
) where
    T: Send + 'static,
    Err: Into<UiError> + Send + 'static,
    Fut: Future<Output = Result<T, Err>> + Send + 'static,
{
    let Some(client) = services.connection.read(cx).client() else {
        let error = UiError {
            code: "server_disconnected".into(),
            message: "Not connected to the Hyprlayer server.".into(),
            remedy: None,
        };
        done(this, Err(error), window, cx);
        return;
    };
    let call = call(client);
    let landed = services
        .io
        .spawn(async move { call.await.map_err(Into::into) });
    cx.spawn_in(window, async move |this, cx| {
        let result = landed.await.unwrap_or_else(|_| {
            Err(UiError {
                code: "cancelled".into(),
                message: "The call was cancelled.".into(),
                remedy: None,
            })
        });
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
    .detach();
}

pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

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
