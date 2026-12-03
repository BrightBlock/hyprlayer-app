//! How this copy was installed, which decides how it updates. Packaging writes `install-source`
//! next to the real binary; a macOS bundle is recognised by its path, so nothing is written
//! inside `Contents/MacOS`. Neither means a dev build, which never checks.

use std::path::Path;

use super::manifest::{DARWIN_AARCH64, LINUX_DEB, LINUX_RPM, WINDOWS_X86_64};
use super::names::{AUR_PACKAGE, AUR_RC_PACKAGE};
use super::ReleaseChannel;

const FILE: &str = "install-source";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSource {
    MacApp,
    Nsis,
    Deb,
    Rpm,
    Aur,
    AurRc,
}

impl InstallSource {
    /// The `install-source` file's values.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "nsis" => Some(Self::Nsis),
            "deb" => Some(Self::Deb),
            "rpm" => Some(Self::Rpm),
            "aur" => Some(Self::Aur),
            "aur-rc" => Some(Self::AurRc),
            _ => None,
        }
    }

    /// `exe` is the running binary; a Linux package's `/usr/bin` symlink is resolved first, since
    /// the file sits beside the real one in `/usr/lib/hyprlayer-desktop`.
    pub fn detect(exe: &Path) -> Option<Self> {
        if in_app_bundle(exe) {
            return Some(Self::MacApp);
        }
        let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
        let file = real.parent()?.join(FILE);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                log::warn!(
                    "cannot read {}; not checking for updates: {e}",
                    file.display()
                );
                return None;
            }
        };
        let source = Self::parse(&text);
        if source.is_none() {
            log::warn!(
                "{} says {:?}; not checking for updates",
                file.display(),
                text.trim()
            );
        }
        source
    }

    /// The manifest key this source installs from. The AUR packages repackage the deb.
    pub fn platform_key(self) -> &'static str {
        match self {
            Self::MacApp => DARWIN_AARCH64,
            Self::Nsis => WINDOWS_X86_64,
            Self::Deb | Self::Aur | Self::AurRc => LINUX_DEB,
            Self::Rpm => LINUX_RPM,
        }
    }

    pub fn self_updates(self) -> bool {
        matches!(self, Self::MacApp | Self::Nsis)
    }

    pub fn default_channel(self) -> ReleaseChannel {
        self.package_channel().unwrap_or(ReleaseChannel::Stable)
    }

    /// An AUR install's channel is the package it installed, whatever the channel file says.
    pub fn package_channel(self) -> Option<ReleaseChannel> {
        match self {
            Self::Aur => Some(ReleaseChannel::Stable),
            Self::AurRc => Some(ReleaseChannel::Rc),
            _ => None,
        }
    }

    pub fn aur_package(self) -> Option<&'static str> {
        match self {
            Self::Aur => Some(AUR_PACKAGE),
            Self::AurRc => Some(AUR_RC_PACKAGE),
            _ => None,
        }
    }

    /// Installs the other channel's package; paru asks to replace this one, and the answer is y.
    pub fn aur_switch_line(self) -> Option<String> {
        let other = match self {
            Self::Aur => AUR_RC_PACKAGE,
            Self::AurRc => AUR_PACKAGE,
            _ => return None,
        };
        Some(format!("paru -S {other}"))
    }
}

/// `<name>.app/Contents/MacOS/<exe>`, as a bundle is laid out.
fn in_app_bundle(exe: &Path) -> bool {
    let Some(macos) = exe.parent() else {
        return false;
    };
    let contents = macos.parent();
    let bundle = contents.and_then(Path::parent);
    macos.file_name().is_some_and(|n| n == "MacOS")
        && contents
            .and_then(Path::file_name)
            .is_some_and(|n| n == "Contents")
        && bundle
            .and_then(Path::extension)
            .is_some_and(|ext| ext == "app")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_install_source_value_parses() {
        let cases = [
            ("nsis", Some(InstallSource::Nsis)),
            ("deb\n", Some(InstallSource::Deb)),
            ("rpm", Some(InstallSource::Rpm)),
            ("aur", Some(InstallSource::Aur)),
            (" aur-rc\r\n", Some(InstallSource::AurRc)),
            ("macapp", None),
            ("", None),
        ];
        for (text, source) in cases {
            assert_eq!(InstallSource::parse(text), source, "{text:?}");
        }
    }

    #[test]
    fn a_bundle_path_is_a_mac_app_and_a_bare_binary_is_a_dev_build() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("Hyprlayer.app/Contents/MacOS/Hyprlayer");
        assert_eq!(InstallSource::detect(&bundled), Some(InstallSource::MacApp));
        let bare = dir.path().join("target/debug/hyprlayer-native");
        assert_eq!(InstallSource::detect(&bare), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_binary_reads_the_file_beside_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("usr/lib/hyprlayer-desktop");
        let bin = dir.path().join("usr/bin");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(lib.join("hyprlayer-desktop"), "").unwrap();
        std::fs::write(lib.join(FILE), "aur-rc\n").unwrap();
        std::os::unix::fs::symlink(lib.join("hyprlayer-desktop"), bin.join("Hyprlayer")).unwrap();
        assert_eq!(
            InstallSource::detect(&bin.join("Hyprlayer")),
            Some(InstallSource::AurRc)
        );
    }

    #[test]
    fn only_the_aur_packages_fix_the_channel() {
        assert_eq!(InstallSource::Aur.default_channel(), ReleaseChannel::Stable);
        assert_eq!(InstallSource::AurRc.default_channel(), ReleaseChannel::Rc);
        assert_eq!(InstallSource::Nsis.package_channel(), None);
        assert_eq!(
            InstallSource::Aur.aur_switch_line().as_deref(),
            Some("paru -S hyprlayer-desktop-rc-bin")
        );
        assert_eq!(
            InstallSource::AurRc.aur_switch_line().as_deref(),
            Some("paru -S hyprlayer-desktop-bin")
        );
        assert_eq!(InstallSource::Deb.aur_switch_line(), None);
    }
}
