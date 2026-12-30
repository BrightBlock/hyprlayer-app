//! How this copy was installed, which decides how it updates. Packaging writes `install-source`
//! next to the real binary; a macOS bundle is recognised by its path, so nothing is written
//! inside `Contents/MacOS`. Neither means a dev build, which never checks.

use std::path::Path;

use super::ReleaseChannel;
use super::manifest::{DARWIN_AARCH64, LINUX_DEB, LINUX_RPM, WINDOWS_X86_64};
use super::names::{AUR_RC, AUR_STABLE};

const FILE: &str = "install-source";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RpmManager {
    #[default]
    Dnf,
    Zypper,
}

impl RpmManager {
    pub fn from_os_release(text: &str) -> Self {
        let is_opensuse = ["ID", "ID_LIKE"].into_iter().any(|key| {
            os_release_value(text, key).is_some_and(|value| value.split_whitespace().any(is_suse))
        });
        match is_opensuse {
            true => Self::Zypper,
            false => Self::Dnf,
        }
    }

    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            ["/etc/os-release", "/usr/lib/os-release"]
                .into_iter()
                .find_map(|path| std::fs::read_to_string(path).ok())
                .map_or(Self::Dnf, |text| Self::from_os_release(&text))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Dnf
        }
    }
}

fn os_release_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|line| {
        let value = line.trim().strip_prefix(key)?.strip_prefix('=')?;
        Some(
            value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(value),
        )
    })
}

fn is_suse(token: &str) -> bool {
    token.eq_ignore_ascii_case("suse")
        || token.eq_ignore_ascii_case("opensuse")
        || token.eq_ignore_ascii_case("sles")
        || token.eq_ignore_ascii_case("sled")
        || token
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("opensuse-"))
}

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
            Self::Aur => Some(AUR_STABLE),
            Self::AurRc => Some(AUR_RC),
            _ => None,
        }
    }

    /// Installs the other channel's package; paru asks to replace this one, and the answer is y.
    pub fn aur_switch_line(self) -> Option<String> {
        let other = match self {
            Self::Aur => AUR_RC,
            Self::AurRc => AUR_STABLE,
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
