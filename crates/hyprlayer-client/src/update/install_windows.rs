//! The Windows self-update, on the installer contract shared with 0.9.x installs so one
//! `installer.nsi` serves every upgrade: the setup waits for `$INSTDIR\Hyprlayer.exe` to exit,
//! installs, records the outcome in `update-result.txt` and relaunches the app.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{UpdateError, names};

/// Passive (progress, no prompts), relaunch when done, and update in place: `/P /R /UPDATE`.
const ARGS: [&str; 3] = ["/P", "/R", "/UPDATE"];

/// Starts `setup` so it outlives this process, which must quit next: the installer waits up to
/// 30 s for the app's exe to exit before it touches `$INSTDIR`. Call it on a tokio runtime.
pub fn spawn(setup: &Path) -> Result<(), UpdateError> {
    let mut cmd = tokio::process::Command::new(setup);
    cmd.args(ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hyprlayer_core::process::spawn_orphan(&mut cmd)
        .map(drop)
        .map_err(|e| UpdateError::Install(format!("could not start {}: {e}", setup.display())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallerResult {
    Installed(String),
    /// The installer step that failed: `stop-app`, `park-server`, `files`, `registry` or
    /// `shortcuts`.
    Failed(String),
}

/// `%LOCALAPPDATA%\HyprlayerDesktop\update-result.txt`, where `installer.nsi` leaves its outcome.
pub fn marker_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| {
        dir.join(names::WINDOWS_MARKER_DIR)
            .join("update-result.txt")
    })
}

/// Read once: the file goes, so a failure shows on one launch only.
pub fn take_result(marker: &Path) -> Option<InstallerResult> {
    let text = std::fs::read_to_string(marker).ok()?;
    if let Err(e) = std::fs::remove_file(marker) {
        log::warn!("could not remove {}: {e}", marker.display());
    }
    let result = parse(&text);
    if result.is_none() {
        log::warn!("{} says {:?}", marker.display(), text.trim());
    }
    result
}

/// `ok <version>` or `failed <step>`.
fn parse(text: &str) -> Option<InstallerResult> {
    let (word, rest) = text.trim().trim_start_matches('\u{feff}').split_once(' ')?;
    let rest = rest.trim().to_string();
    match word {
        "ok" => Some(InstallerResult::Installed(rest)),
        "failed" => Some(InstallerResult::Failed(rest)),
        _ => None,
    }
}
