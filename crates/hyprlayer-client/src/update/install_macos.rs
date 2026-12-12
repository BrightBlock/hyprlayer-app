//! The macOS self-update: the verified `.app.tar.gz` is unpacked beside the running bundle and
//! renamed into its place, the old one kept as `<name>.app.old` until the next launch. Plain fs
//! calls, so it runs and is tested on any OS; only [`Codesign`] needs macOS.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::UpdateError;

/// The checks a new bundle passes before it replaces the running one.
pub trait CodeSign {
    /// `codesign --verify --deep --strict`.
    fn verify(&self, bundle: &Path) -> Result<(), String>;
    /// The signing team; `None` for an ad-hoc signature, so two ad-hoc bundles match.
    fn team(&self, bundle: &Path) -> Result<Option<String>, String>;
}

pub struct Codesign;

impl CodeSign for Codesign {
    fn verify(&self, bundle: &Path) -> Result<(), String> {
        codesign(&["--verify", "--deep", "--strict"], bundle).map(drop)
    }

    fn team(&self, bundle: &Path) -> Result<Option<String>, String> {
        let details = codesign(&["-dv", "--verbose=2"], bundle)?;
        Ok(details
            .lines()
            .find_map(|line| line.strip_prefix("TeamIdentifier="))
            .map(str::trim)
            .filter(|team| *team != "not set")
            .map(str::to_string))
    }
}

/// codesign reports on stderr, success or not.
fn codesign(args: &[&str], bundle: &Path) -> Result<String, String> {
    let output = Command::new("codesign")
        .args(args)
        .arg(bundle)
        .output()
        .map_err(|e| format!("could not run codesign: {e}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stderr)
    } else {
        Err(stderr.trim().to_string())
    }
}

/// The bundle `exe` runs from. A crash mid-swap can leave the Dock launching `<name>.app.old`;
/// the bundle is still `<name>.app`, which [`recover`] puts back.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let bundle = exe.parent()?.parent()?.parent()?;
    let name = bundle.file_name()?.to_str()?;
    let name = name.strip_suffix(".old").unwrap_or(name);
    name.ends_with(".app").then(|| bundle.with_file_name(name))
}

fn old_path(bundle: &Path) -> PathBuf {
    let mut name = bundle.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    bundle.with_file_name(name)
}

/// Gatekeeper runs a quarantined app from a read-only copy under `AppTranslocation`, and a disk
/// image is read-only, so neither can be replaced in place.
pub fn check_location(bundle: &Path) -> Result<(), UpdateError> {
    let text = bundle.to_string_lossy();
    if text.contains("/AppTranslocation/") || text.starts_with("/Volumes/") {
        return Err(UpdateError::NotInApplications);
    }
    let parent = parent(bundle)?;
    let probe = parent.join(format!(".hyprlayer-update-probe-{}", std::process::id()));
    std::fs::create_dir(&probe)
        .and_then(|()| std::fs::remove_dir(&probe))
        .map_err(|_| UpdateError::NotWritable(parent.display().to_string()))
}

fn parent(bundle: &Path) -> Result<&Path, UpdateError> {
    bundle
        .parent()
        .ok_or_else(|| UpdateError::Install(format!("{} has no parent", bundle.display())))
}

/// Replaces `bundle` with the one in `tarball`. Anything short of a clean swap leaves `bundle`
/// as it was.
pub fn install(tarball: &Path, bundle: &Path, codesign: &dyn CodeSign) -> Result<(), UpdateError> {
    check_location(bundle)?;
    let name = bundle.file_name().unwrap_or_default().to_string_lossy();
    let staging = parent(bundle)?.join(format!(".{name}.update"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir(&staging)
        .map_err(|e| UpdateError::Install(format!("{}: {e}", staging.display())))?;
    let result = unpack(tarball, &staging)
        .and_then(|new| check_signature(&new, bundle, codesign).map(|()| new))
        .and_then(|new| {
            swap(&new, bundle).map_err(|e| UpdateError::Install(format!("the swap failed: {e}")))
        });
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// The tarball holds one `<name>.app` at its root, as Tauri's updater tarball does.
fn unpack(tarball: &Path, staging: &Path) -> Result<PathBuf, UpdateError> {
    let output = Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(staging)
        .output()
        .map_err(|e| UpdateError::Install(format!("could not run tar: {e}")))?;
    if !output.status.success() {
        return Err(UpdateError::Install(format!(
            "could not unpack {}: {}",
            tarball.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let apps: Vec<PathBuf> = std::fs::read_dir(staging)
        .map_err(|e| UpdateError::Install(e.to_string()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "app") && path.is_dir())
        .collect();
    match apps.as_slice() {
        [app] => Ok(app.clone()),
        _ => Err(UpdateError::Install(format!(
            "{} holds {} app bundles, not one",
            tarball.display(),
            apps.len()
        ))),
    }
}

fn check_signature(new: &Path, running: &Path, codesign: &dyn CodeSign) -> Result<(), UpdateError> {
    codesign.verify(new).map_err(UpdateError::CodeSign)?;
    let (theirs, ours) = (
        codesign.team(new).map_err(UpdateError::CodeSign)?,
        codesign.team(running).map_err(UpdateError::CodeSign)?,
    );
    if theirs != ours {
        return Err(UpdateError::CodeSign(format!(
            "the update is signed by team {}, this app by {}",
            theirs.as_deref().unwrap_or("(ad hoc)"),
            ours.as_deref().unwrap_or("(ad hoc)")
        )));
    }
    Ok(())
}

/// Two renames on one volume. If the second fails, the first is undone.
pub fn swap(new: &Path, bundle: &Path) -> std::io::Result<()> {
    let old = old_path(bundle);
    if old.exists() {
        std::fs::remove_dir_all(&old)?;
    }
    std::fs::rename(bundle, &old)?;
    std::fs::rename(new, bundle).inspect_err(|_| {
        if let Err(e) = std::fs::rename(&old, bundle) {
            log::error!(
                "could not put {} back after a failed update: {e}",
                bundle.display()
            );
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovered {
    Nothing,
    /// The update went in; the bundle it replaced is gone.
    RemovedOld,
    /// The update never went in; the old bundle is back in place.
    Restored,
}

/// At launch: a leftover `.old` beside a bundle is deleted, and one with no bundle beside it is
/// renamed back.
pub fn recover(bundle: &Path) -> std::io::Result<Recovered> {
    let old = old_path(bundle);
    if !old.exists() {
        return Ok(Recovered::Nothing);
    }
    if bundle.exists() {
        std::fs::remove_dir_all(&old).map(|()| Recovered::RemovedOld)
    } else {
        std::fs::rename(&old, bundle).map(|()| Recovered::Restored)
    }
}
