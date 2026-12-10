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
struct Requested(bool);

impl Global for Requested {}

pub fn requested(cx: &App) -> bool {
    cx.try_global::<Requested>().is_some_and(|r| r.0)
}

pub fn relaunch(cx: &mut App) {
    cx.default_global::<Requested>().0 = true;
    let Some(args) = cx.try_global::<Relaunch>().map(|r| r.args.clone()) else {
        log::info!("a relaunch was requested; this window cannot relaunch itself");
        return;
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn only(present: &'static str) -> impl Fn(&Path) -> bool {
        move |p| p == Path::new(present)
    }

    #[test]
    fn a_binary_still_in_place_relaunches_as_is() {
        let exe = PathBuf::from("/opt/hl/hyprlayer-native");
        assert_eq!(
            relaunch_path(exe.clone(), only("/opt/hl/hyprlayer-native")),
            exe
        );
    }

    #[test]
    fn a_replaced_binary_relaunches_the_new_one_at_its_path() {
        assert_eq!(
            relaunch_path(
                PathBuf::from("/opt/hl/hyprlayer-native (deleted)"),
                only("/opt/hl/hyprlayer-native"),
            ),
            PathBuf::from("/opt/hl/hyprlayer-native"),
        );
    }

    #[test]
    fn a_removed_binary_keeps_the_path_so_the_spawn_reports_it() {
        let exe = PathBuf::from("/opt/hl/hyprlayer-native (deleted)");
        assert_eq!(relaunch_path(exe.clone(), |_| false), exe);
    }

    #[test]
    fn a_file_really_named_deleted_is_left_alone() {
        let exe = PathBuf::from("/opt/hl/app (deleted)");
        assert_eq!(
            relaunch_path(exe.clone(), only("/opt/hl/app (deleted)")),
            exe
        );
    }
}
