//! A copy of the server this machine's profile runs, kept in the app's own data directory so a
//! local update has something to roll back to. An app update replaces the bundled binary (the
//! macOS bundle, `/usr/bin`, the AppImage, the Windows install directory) while the old server
//! still runs, so the copy is taken earlier: whenever the desktop is attached to a server whose
//! build is the binary it ships. Only one version is kept: attaching to a newer one replaces it.
//!
//! On this machine it is `<app data dir>/server-kept/<version>/hyprlayer-server`, beside a
//! `build` file holding the binary's sha256.

use std::path::{Path, PathBuf};

const DIR: &str = "server-kept";
const BUILD: &str = "build";

pub const SERVER_FILE: &str = if cfg!(windows) {
    "hyprlayer-server.exe"
} else {
    "hyprlayer-server"
};

/// A version that is safe as a directory name.
fn path_safe(version: &str) -> bool {
    !version.is_empty()
        && !version.starts_with('.')
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
}

fn slot(app_data_dir: &Path, version: &str) -> PathBuf {
    app_data_dir.join(DIR).join(version)
}

/// The kept binary of `version`, if one is here.
pub fn find(app_data_dir: &Path, version: &str) -> Option<PathBuf> {
    let path = slot(app_data_dir, version).join(SERVER_FILE);
    (path_safe(version) && path.is_file()).then_some(path)
}

/// Every version kept here.
pub fn versions(app_data_dir: &Path) -> Vec<String> {
    std::fs::read_dir(app_data_dir.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|version| find(app_data_dir, version).is_some())
        .collect()
}

/// Keeps `bin`, which hashes to `build`, as `version`'s server, and removes every other
/// version. A copy that does not hash to `build` is not kept.
pub fn keep(app_data_dir: &Path, version: &str, bin: &Path, build: &str) -> std::io::Result<()> {
    if !path_safe(version) {
        return Err(std::io::Error::other(format!(
            "{version} is not a version to keep"
        )));
    }
    let dir = slot(app_data_dir, version);
    let kept = std::fs::read_to_string(dir.join(BUILD)).is_ok_and(|b| b.trim() == build)
        && dir.join(SERVER_FILE).is_file();
    if !kept {
        let part = app_data_dir.join(DIR).join(format!(".{version}.part"));
        let _ = std::fs::remove_dir_all(&part);
        std::fs::create_dir_all(&part)?;
        hyprlayer_core::process::copy_executable(bin, &part.join(SERVER_FILE))?;
        let copied = crate::provision::sha256_file_sync(&part.join(SERVER_FILE))?;
        if copied != build {
            let _ = std::fs::remove_dir_all(&part);
            return Err(std::io::Error::other(format!(
                "{} changed while it was copied",
                bin.display()
            )));
        }
        std::fs::write(part.join(BUILD), build)?;
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&part, &dir)?;
    }
    prune(app_data_dir, version);
    Ok(())
}

fn prune(app_data_dir: &Path, keep: &str) {
    let others = std::fs::read_dir(app_data_dir.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str() != Some(keep));
    for entry in others {
        if let Err(e) = std::fs::remove_dir_all(entry.path()) {
            log::warn!("could not remove {}: {e}", entry.path().display());
        }
    }
}
