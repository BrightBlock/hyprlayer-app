//! A host switch restarts the client, since the server a window talks to is fixed at launch. The
//! new process keeps this one's profile flags and waits for its instance lock.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{App, Global};

use crate::navigation::toast::{self, Toast, Tone};

/// Set on the relaunched process, so it waits for the lock rather than asking this one to focus.
pub const ENV: &str = "HYPRLAYER_NATIVE_RELAUNCH";
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// The real app's argv for a relaunch; a test window has none and only records the request.
pub struct Relaunch {
    pub args: Vec<String>,
}

impl Global for Relaunch {}

#[derive(Default)]
struct Requested {
    requested: bool,
    open: Option<String>,
}

impl Global for Requested {}

pub fn requested(cx: &App) -> bool {
    cx.try_global::<Requested>().is_some_and(|r| r.requested)
}

pub fn requested_open(cx: &App) -> Option<String> {
    cx.try_global::<Requested>().and_then(|r| r.open.clone())
}

pub fn relaunch(cx: &mut App) {
    relaunch_with_open(None, cx);
}

pub fn relaunch_with_open(open: Option<String>, cx: &mut App) {
    {
        let req = cx.default_global::<Requested>();
        req.requested = true;
        req.open = open.clone();
    }
    let Some(mut args) = cx.try_global::<Relaunch>().map(|r| r.args.clone()) else {
        log::info!("a relaunch was requested; this window cannot relaunch itself");
        return;
    };
    if let Some(target) = open {
        args.push("--open".to_string());
        args.push(target);
    }
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(relaunch_path(exe, Path::exists))
            .args(&args)
            .env(ENV, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    });
    match spawned {
        Ok(child) => log::info!("relaunching as pid {}", child.id()),
        Err(e) => {
            log::error!("could not relaunch: {e}");
            toast::show(
                Toast::new("Could not relaunch Hyprlayer", Tone::Bad)
                    .body(format!("{e}. Quit and open it again.")),
                cx,
            );
            return;
        }
    }
    cx.quit();
}

/// Linux's `/proc/self/exe` names a binary replaced on disk since launch as `<path> (deleted)`;
/// the new binary at `<path>` is the one to start.
fn relaunch_path(exe: PathBuf, exists: impl Fn(&Path) -> bool) -> PathBuf {
    if exists(&exe) {
        return exe;
    }
    exe.to_str()
        .and_then(|s| s.strip_suffix(" (deleted)"))
        .map(PathBuf::from)
        .filter(|replaced| exists(replaced))
        .unwrap_or(exe)
}

/// How long a relaunched process waits for the one it replaces to let go of the profile.
pub fn lock_deadline() -> Option<Instant> {
    std::env::var_os(ENV).map(|_| Instant::now() + LOCK_WAIT)
}
