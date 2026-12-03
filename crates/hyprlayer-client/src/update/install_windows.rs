//! The Windows self-update, on the Tauri updater's installer contract so one `installer.nsi`
//! serves both: the setup waits for `$INSTDIR\Hyprlayer.exe` to exit, installs, records the
//! outcome in `update-result.txt` and relaunches the app.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{names, UpdateError};

/// Passive (progress, no prompts), relaunch when done, and update in place: Tauri's own
/// `/P /R /UPDATE`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("update-result.txt");
        std::fs::write(&marker, "failed copy\r\n").unwrap();
        assert_eq!(
            take_result(&marker),
            Some(InstallerResult::Failed("copy".into()))
        );
        assert!(!marker.exists());
        assert_eq!(take_result(&marker), None);
    }

    #[test]
    fn both_marker_shapes_parse() {
        assert_eq!(
            parse("ok 0.10.0-rc.2\n"),
            Some(InstallerResult::Installed("0.10.0-rc.2".into()))
        );
        assert_eq!(
            parse("failed wait-for-exit"),
            Some(InstallerResult::Failed("wait-for-exit".into()))
        );
        assert_eq!(parse("ok"), None);
        assert_eq!(parse("done 1.0.0"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_installer_gets_tauris_update_flags() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let args = dir.path().join("args");
        let setup = dir.path().join("setup.sh");
        std::fs::write(
            &setup,
            format!(
                "#!/bin/sh\necho \"$@\" > {}.tmp\nmv {0}.tmp {0}\n",
                args.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&setup, std::fs::Permissions::from_mode(0o755)).unwrap();

        spawn(&setup).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !args.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            std::fs::read_to_string(&args).unwrap().trim(),
            "/P /R /UPDATE"
        );
    }
}
