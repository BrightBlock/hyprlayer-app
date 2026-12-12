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

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(dir: &Path, bytes: &str) -> (PathBuf, String) {
        let path = dir.join(format!("bin-{bytes}"));
        std::fs::write(&path, bytes).unwrap();
        let build = crate::provision::sha256_file_sync(&path).unwrap();
        (path, build)
    }

    #[test]
    fn a_kept_server_survives_its_source_and_replaces_the_one_before() {
        let data = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let (old, old_build) = binary(src.path(), "0.9.8");
        keep(data.path(), "0.9.8", &old, &old_build).unwrap();
        std::fs::remove_file(&old).unwrap();
        let kept = find(data.path(), "0.9.8").unwrap();
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "0.9.8");

        let (new, new_build) = binary(src.path(), "0.9.9");
        keep(data.path(), "0.9.9", &new, &new_build).unwrap();
        assert_eq!(versions(data.path()), vec!["0.9.9".to_string()]);
        assert_eq!(find(data.path(), "0.9.8"), None);
    }

    #[test]
    fn a_copy_that_is_not_the_build_is_not_kept() {
        let data = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let (bin, _) = binary(src.path(), "0.9.9");
        assert!(keep(data.path(), "0.9.9", &bin, "not-its-hash").is_err());
        assert!(keep(data.path(), "../escape", &bin, "x").is_err());
        assert!(versions(data.path()).is_empty());
    }
}
