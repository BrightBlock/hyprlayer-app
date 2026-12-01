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
    Act {
        identifier: String,
    },
    /// `fail_opens` answers each open as a failed launch, for a scenario's failure path.
    Record {
        log: Vec<Effect>,
        fail_opens: bool,
    },
}

impl Default for Effects {
    fn default() -> Self {
        Self::Record {
            log: Vec::new(),
            fail_opens: false,
        }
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
    if let Err(e) = try_run(effect, cx) {
        log::warn!("{e}");
    }
}

/// `run`, answering whether the effect started.
pub fn try_run(effect: Effect, cx: &mut App) -> Result<(), String> {
    match cx.default_global::<Effects>() {
        Effects::Record { log, fail_opens } => {
            let failed = *fail_opens && matches!(effect, Effect::OpenPath { .. });
            log.push(effect);
            if failed {
                Err("the recorder failed this open".into())
            } else {
                Ok(())
            }
        }
        Effects::Act { identifier } => {
            let identifier = identifier.clone();
            perform(effect, &identifier, cx)
        }
    }
}

/// The recorder answers each later open as failed; performed effects are untouched.
pub fn fail_opens(on: bool, cx: &mut App) {
    if let Effects::Record { fail_opens, .. } = cx.default_global::<Effects>() {
        *fail_opens = on;
    }
}

/// The recording for the state dump; `null` when effects are performed.
pub fn dump(cx: &App) -> Value {
    match cx.try_global::<Effects>() {
        Some(Effects::Act { .. }) => Value::Null,
        Some(Effects::Record { log, .. }) => json!(log),
        None => json!([]),
    }
}

fn perform(effect: Effect, identifier: &str, cx: &mut App) -> Result<(), String> {
    match effect {
        Effect::Copy { text } => cx.write_to_clipboard(ClipboardItem::new_string(text)),
        Effect::OpenPath { path, app: None } => cx.open_with_system(&path),
        Effect::OpenPath {
            path,
            app: Some(app),
        } => {
            let what = format!("opening {} in {app}", path.display());
            return spawn(&what, open_with(&path, &app));
        }
        Effect::Reveal { path } => cx.reveal_path(&path),
        Effect::OpenUrl { url } => cx.open_url(&url),
        Effect::Sound => return sound(),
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
    Ok(())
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

fn sound() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut afplay = Command::new("/usr/bin/afplay");
        afplay.arg("/System/Library/Sounds/Funk.aiff");
        spawn("afplay", afplay)
    }
    #[cfg(not(target_os = "macos"))]
    Ok(())
}

/// Reaped on its own thread, so a finished child leaves no zombie. `open -a` with a missing app
/// starts and then exits non-zero, so the exit is logged too.
fn spawn(what: &str, mut command: Command) -> Result<(), String> {
    let mut child = command.spawn().map_err(|e| format!("{what} failed: {e}"))?;
    let what = what.to_string();
    drop(std::thread::spawn(move || match child.wait() {
        Ok(status) if !status.success() => log::warn!("{what} failed: {status}"),
        Ok(_) => {}
        Err(e) => log::warn!("{what} failed: {e}"),
    }));
    Ok(())
}
