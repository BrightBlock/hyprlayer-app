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

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "Contents/MacOS/Hyprlayer";

    /// `team` answers `new_team` for the unpacked bundle and `running_team` for the installed one.
    struct Stub {
        invalid: bool,
        new_team: Option<&'static str>,
        running_team: Option<&'static str>,
    }

    impl Stub {
        fn ad_hoc() -> Self {
            Self {
                invalid: false,
                new_team: None,
                running_team: None,
            }
        }
    }

    impl CodeSign for Stub {
        fn verify(&self, _: &Path) -> Result<(), String> {
            if self.invalid {
                Err("a sealed resource is missing or invalid".into())
            } else {
                Ok(())
            }
        }

        fn team(&self, bundle: &Path) -> Result<Option<String>, String> {
            let staged = bundle.to_string_lossy().contains(".update");
            let team = if staged {
                self.new_team
            } else {
                self.running_team
            };
            Ok(team.map(str::to_string))
        }
    }

    fn make_bundle(at: &Path, contents: &str) {
        std::fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        std::fs::write(at.join(EXE), contents).unwrap();
    }

    fn read_exe(bundle: &Path) -> String {
        std::fs::read_to_string(bundle.join(EXE)).unwrap()
    }

    /// `Hyprlayer.app` holding `contents`, tarred the way the release tarball is.
    fn make_tarball(dir: &Path, contents: &str) -> PathBuf {
        let src = dir.join("src");
        make_bundle(&src.join("Hyprlayer.app"), contents);
        let tarball = dir.join("hyprlayer-desktop_0.10.0-rc.2_aarch64.app.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&src)
            .arg("Hyprlayer.app")
            .status()
            .unwrap();
        assert!(status.success());
        tarball
    }

    fn leftovers(apps: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(apps)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_update_swaps_the_bundle_and_keeps_the_old_one_aside() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = apps.join("Hyprlayer.app");
        make_bundle(&bundle, "rc.1");
        let tarball = make_tarball(dir.path(), "rc.2");

        install(&tarball, &bundle, &Stub::ad_hoc()).unwrap();

        assert_eq!(read_exe(&bundle), "rc.2");
        assert_eq!(read_exe(&apps.join("Hyprlayer.app.old")), "rc.1");
        assert_eq!(leftovers(&apps), ["Hyprlayer.app", "Hyprlayer.app.old"]);
    }

    #[test]
    fn a_failure_mid_swap_puts_the_old_bundle_back() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Hyprlayer.app");
        make_bundle(&bundle, "rc.1");

        let missing = dir.path().join(".Hyprlayer.app.update/Hyprlayer.app");
        assert!(swap(&missing, &bundle).is_err());

        assert_eq!(read_exe(&bundle), "rc.1");
        assert_eq!(leftovers(dir.path()), ["Hyprlayer.app"]);
    }

    #[test]
    fn a_bad_signature_or_another_team_changes_nothing() {
        let refusals = [
            Stub {
                invalid: true,
                ..Stub::ad_hoc()
            },
            Stub {
                new_team: Some("OTHERTEAM1"),
                running_team: Some("BRIGHTBLK1"),
                ..Stub::ad_hoc()
            },
            Stub {
                new_team: None,
                running_team: Some("BRIGHTBLK1"),
                ..Stub::ad_hoc()
            },
        ];
        for stub in refusals {
            let dir = tempfile::tempdir().unwrap();
            let apps = dir.path().join("Applications");
            let bundle = apps.join("Hyprlayer.app");
            make_bundle(&bundle, "rc.1");
            let tarball = make_tarball(dir.path(), "rc.2");

            let err = install(&tarball, &bundle, &stub).unwrap_err();
            assert!(matches!(err, UpdateError::CodeSign(_)), "{err:?}");
            assert_eq!(read_exe(&bundle), "rc.1");
            assert_eq!(leftovers(&apps), ["Hyprlayer.app"]);
        }
    }

    #[test]
    fn the_same_team_installs() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Applications/Hyprlayer.app");
        make_bundle(&bundle, "rc.1");
        let tarball = make_tarball(dir.path(), "rc.2");
        let stub = Stub {
            new_team: Some("BRIGHTBLK1"),
            running_team: Some("BRIGHTBLK1"),
            ..Stub::ad_hoc()
        };
        install(&tarball, &bundle, &stub).unwrap();
        assert_eq!(read_exe(&bundle), "rc.2");
    }

    #[test]
    fn a_tarball_that_is_not_one_bundle_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = apps.join("Hyprlayer.app");
        make_bundle(&bundle, "rc.1");
        let garbage = dir.path().join("garbage.tar.gz");
        std::fs::write(&garbage, "not a tarball").unwrap();

        assert!(matches!(
            install(&garbage, &bundle, &Stub::ad_hoc()),
            Err(UpdateError::Install(_))
        ));
        assert_eq!(read_exe(&bundle), "rc.1");
        assert_eq!(leftovers(&apps), ["Hyprlayer.app"]);
    }

    #[test]
    fn launch_removes_an_old_bundle_beside_a_good_one() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Hyprlayer.app");
        make_bundle(&bundle, "rc.2");
        make_bundle(&dir.path().join("Hyprlayer.app.old"), "rc.1");

        assert_eq!(recover(&bundle).unwrap(), Recovered::RemovedOld);
        assert_eq!(leftovers(dir.path()), ["Hyprlayer.app"]);
        assert_eq!(read_exe(&bundle), "rc.2");
        assert_eq!(recover(&bundle).unwrap(), Recovered::Nothing);
    }

    #[test]
    fn launch_renames_an_old_bundle_back_when_the_bundle_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Hyprlayer.app.old");
        make_bundle(&old, "rc.1");
        let bundle = bundle_of(&old.join(EXE)).unwrap();
        assert_eq!(bundle, dir.path().join("Hyprlayer.app"));

        assert_eq!(recover(&bundle).unwrap(), Recovered::Restored);
        assert_eq!(leftovers(dir.path()), ["Hyprlayer.app"]);
        assert_eq!(read_exe(&bundle), "rc.1");
    }

    #[test]
    fn a_translocated_or_mounted_app_is_refused() {
        for bundle in [
            "/private/var/folders/xy/abc/T/AppTranslocation/1234-5678/d/Hyprlayer.app",
            "/Volumes/Hyprlayer/Hyprlayer.app",
        ] {
            assert!(
                matches!(
                    check_location(Path::new(bundle)),
                    Err(UpdateError::NotInApplications)
                ),
                "{bundle}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_the_user_cannot_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("Applications");
        let bundle = apps.join("Hyprlayer.app");
        make_bundle(&bundle, "rc.1");
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = check_location(&bundle);
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(result, Err(UpdateError::NotWritable(_))),
            "{result:?}"
        );
    }

    #[test]
    fn only_a_bundled_binary_has_a_bundle() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/Hyprlayer.app/Contents/MacOS/Hyprlayer"
            )),
            Some(PathBuf::from("/Applications/Hyprlayer.app"))
        );
        assert_eq!(
            bundle_of(Path::new("/home/me/src/target/debug/hyprlayer-native")),
            None
        );
    }
}
