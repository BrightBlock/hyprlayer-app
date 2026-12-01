//! Every effect outside the app goes through `run`, so a drive build or the E2E tier records it
//! instead: Copy never writes the user's clipboard and Sign in never opens their browser.

use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::{App, ClipboardItem, Global};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Effect {
    Copy {
        text: String,
    },
    /// With the system's default app, or with `app` (an `EditorTarget`'s `open_with`).
    OpenPath {
        path: PathBuf,
        app: Option<String>,
    },
    Reveal {
        path: PathBuf,
    },
    OpenUrl {
        url: String,
    },
    /// Tauri's `play_sound`.
    Sound,
    Notify {
        title: String,
        body: String,
    },
    Quit,
}

/// Uninstalled, it records: only `shell::run` installs `Act`, so a test never touches the machine.
pub enum Effects {
    Act { identifier: String },
    Record(Vec<Effect>),
}

impl Default for Effects {
    fn default() -> Self {
        Self::Record(Vec::new())
    }
}

impl Global for Effects {}

/// `HYPRLAYER_EFFECTS=record` makes a drive build record, for live checks on the user's machine.
pub fn install(identifier: &str, cx: &mut App) {
    let record = cfg!(any(debug_assertions, feature = "drive-bridge"))
        && std::env::var("HYPRLAYER_EFFECTS").is_ok_and(|v| v == "record");
    if record {
        log::info!("recording outside effects instead of performing them");
    }
    cx.set_global(if record {
        Effects::default()
    } else {
        Effects::Act {
            identifier: identifier.to_string(),
        }
    });
}

pub fn run(effect: Effect, cx: &mut App) {
    match cx.default_global::<Effects>() {
        Effects::Record(log) => log.push(effect),
        Effects::Act { identifier } => {
            let identifier = identifier.clone();
            perform(effect, &identifier, cx);
        }
    }
}

/// The recording for the state dump; `null` when effects are performed.
pub fn dump(cx: &App) -> Value {
    match cx.try_global::<Effects>() {
        Some(Effects::Act { .. }) => Value::Null,
        Some(Effects::Record(log)) => json!(log),
        None => json!([]),
    }
}

fn perform(effect: Effect, identifier: &str, cx: &mut App) {
    match effect {
        Effect::Copy { text } => cx.write_to_clipboard(ClipboardItem::new_string(text)),
        Effect::OpenPath { path, app: None } => cx.open_with_system(&path),
        Effect::OpenPath {
            path,
            app: Some(app),
        } => spawn("open", open_with(&path, &app)),
        Effect::Reveal { path } => cx.reveal_path(&path),
        Effect::OpenUrl { url } => cx.open_url(&url),
        Effect::Sound => sound(),
        Effect::Notify { title, body } => {
            let identifier = identifier.to_string();
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = crate::notify::send(&identifier, &title, &body) {
                        log::warn!("could not post a notification: {e}");
                    }
                })
                .detach();
        }
        Effect::Quit => cx.quit(),
    }
}

/// tauri-plugin-opener's `open_path(path, with)`: an app name on macOS, a program elsewhere.
fn open_with(path: &Path, app: &str) -> Command {
    let mut command = if cfg!(target_os = "macos") {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-a").arg(app);
        open
    } else {
        Command::new(app)
    };
    command.arg(path);
    command
}

fn sound() {
    #[cfg(target_os = "macos")]
    {
        let mut afplay = Command::new("/usr/bin/afplay");
        afplay.arg("/System/Library/Sounds/Funk.aiff");
        spawn("afplay", afplay);
    }
}

/// Reaped on its own thread, so a finished child leaves no zombie.
fn spawn(what: &str, mut command: Command) {
    match command.spawn() {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => log::warn!("{what} failed: {e}"),
    }
}
