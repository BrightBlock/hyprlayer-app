//! Every effect outside the app goes through `run`, so a drive build or the E2E tier records it
//! instead: Copy never writes the user's clipboard and Sign in never opens their browser.

use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::{App, ClipboardItem, Global, Task};
use serde::Serialize;
use serde_json::{json, Value};

pub use crate::notify::Refused;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Effect {
    Copy {
        text: String,
    },
    /// X11 and Wayland's primary selection, which middle-click pastes.
    CopyPrimary {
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
        /// The Browser card's app (`openExternalUrl`); `None` is the system default.
        #[serde(skip_serializing_if = "Option::is_none")]
        browser: Option<String>,
    },
    /// Tauri's `play_sound`.
    Sound,
    Notify {
        title: String,
        body: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        workstream_id: Option<String>,
    },
    Quit,
}

/// An effect's kind, which the recorder can be told to fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Op {
    Copy,
    CopyPrimary,
    OpenPath,
    Reveal,
    OpenUrl,
    Sound,
    Notify,
    Quit,
}

impl Effect {
    pub fn op(&self) -> Op {
        match self {
            Self::Copy { .. } => Op::Copy,
            Self::CopyPrimary { .. } => Op::CopyPrimary,
            Self::OpenPath { .. } => Op::OpenPath,
            Self::Reveal { .. } => Op::Reveal,
            Self::OpenUrl { .. } => Op::OpenUrl,
            Self::Sound => Op::Sound,
            Self::Notify { .. } => Op::Notify,
            Self::Quit => Op::Quit,
        }
    }
}

impl Op {
    fn noun(self) -> &'static str {
        match self {
            Self::Copy | Self::CopyPrimary => "copy",
            Self::OpenPath => "open",
            Self::Reveal => "reveal",
            Self::OpenUrl => "link",
            Self::Sound => "sound",
            Self::Notify => "notification",
            Self::Quit => "quit",
        }
    }
}

/// Uninstalled, it records: only `shell::run` installs `Act`, so a test never touches the machine.
pub enum Effects {
    Act {
        identifier: String,
    },
    /// Each effect of a `failing` op is answered as failed, for a scenario's failure paths.
    Record {
        log: Vec<Effect>,
        failing: Vec<Op>,
    },
}

impl Default for Effects {
    fn default() -> Self {
        Self::Record {
            log: Vec::new(),
            failing: Vec::new(),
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

/// The Browser card's choice, an `EditorTarget`'s `open_with`, for `open_link`.
#[derive(Default)]
pub struct LinkBrowser(pub Option<String>);

impl Global for LinkBrowser {}

/// `openExternalUrl`: in the chosen browser, falling back to the system default.
pub fn open_link(url: String, cx: &mut App) {
    let browser = cx.try_global::<LinkBrowser>().and_then(|b| b.0.clone());
    if let Some(browser) = browser {
        let tried = try_run(
            Effect::OpenUrl {
                url: url.clone(),
                browser: Some(browser.clone()),
            },
            cx,
        );
        match tried {
            Ok(()) => return,
            Err(e) => {
                log::warn!("opening a link in {browser} failed, using the system default: {e}")
            }
        }
    }
    run(Effect::OpenUrl { url, browser: None }, cx);
}

/// `run`, answering whether the effect started.
pub fn try_run(effect: Effect, cx: &mut App) -> Result<(), String> {
    match cx.default_global::<Effects>() {
        Effects::Record { log, failing } => {
            let op = effect.op();
            log.push(effect);
            if failing.contains(&op) {
                Err(format!("the recorder failed this {}", op.noun()))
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

/// The recorder answers each later effect of `op` as failed; performed effects are untouched.
pub fn fail(op: Op, on: bool, cx: &mut App) {
    if let Effects::Record { failing, .. } = cx.default_global::<Effects>() {
        failing.retain(|o| *o != op);
        if on {
            failing.push(op);
        }
    }
}

pub fn fail_opens(on: bool, cx: &mut App) {
    fail(Op::OpenPath, on, cx);
}

/// `run` for a notification, answered once the system has (`sendTestNotification`).
pub fn notify(
    title: String,
    body: String,
    workstream_id: Option<String>,
    cx: &mut App,
) -> Task<Result<(), Refused>> {
    match cx.default_global::<Effects>() {
        Effects::Act { identifier } => {
            let identifier = identifier.clone();
            post(identifier, title, body, workstream_id, cx)
        }
        Effects::Record { .. } => Task::ready(
            try_run(
                Effect::Notify {
                    title,
                    body,
                    workstream_id,
                },
                cx,
            )
            .map_err(Refused::Failed),
        ),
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
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        Effect::CopyPrimary { text } => cx.write_to_primary(ClipboardItem::new_string(text)),
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        Effect::CopyPrimary { .. } => {}
        Effect::OpenPath { path, app: None } => cx.open_with_system(&path),
        Effect::OpenPath {
            path,
            app: Some(app),
        } => {
            let what = format!("opening {} in {app}", path.display());
            return spawn(&what, open_with(&path, &app));
        }
        Effect::Reveal { path } => cx.reveal_path(&path),
        Effect::OpenUrl { url, browser: None } => cx.open_url(&url),
        Effect::OpenUrl {
            url,
            browser: Some(browser),
        } => return in_browser(&url, &browser),
        Effect::Sound => return sound(),
        Effect::Notify {
            title,
            body,
            workstream_id,
        } => post(identifier.to_string(), title, body, workstream_id, cx).detach(),
        Effect::Quit => cx.quit(),
    }
    Ok(())
}

/// Off the foreground: the system's answer can take seconds.
fn post(
    identifier: String,
    title: String,
    body: String,
    workstream_id: Option<String>,
    cx: &App,
) -> Task<Result<(), Refused>> {
    cx.background_executor().spawn(async move {
        crate::notify::send(&identifier, &title, &body, workstream_id.as_deref())
            .inspect_err(|e| log::warn!("could not post a notification: {e}"))
    })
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

/// `open -a` starts even for a missing app and then fails, so macOS falls back from its exit.
fn in_browser(url: &str, browser: &str) -> Result<(), String> {
    let what = format!("opening {url} in {browser}");
    let mut child = open_with(Path::new(url), browser)
        .spawn()
        .map_err(|e| format!("{what} failed: {e}"))?;
    let url = url.to_string();
    drop(std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        failed => {
            log::warn!("{what} failed ({failed:?}), using the system default");
            if cfg!(target_os = "macos") {
                let _ = Command::new("/usr/bin/open").arg(&url).status();
            }
        }
    }));
    Ok(())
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

/// Spawns synchronously so ENOENT reaches callers, then reaps on a dedicated thread so long-lived
/// children neither leave zombies nor pin GPUI's background-executor pool.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_reports_missing_binary_synchronously() {
        let err = spawn(
            "opening file in missing app",
            Command::new("/nonexistent/hyprlayer-missing-binary-for-test"),
        )
        .expect_err("missing binary must return an error to the caller");
        assert!(err.contains("opening file in missing app failed"));
    }
}
