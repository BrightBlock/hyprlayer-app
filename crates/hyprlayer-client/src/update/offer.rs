//! What a check offers: the newest release the channel allows, only when it is newer than this
//! build, so leaving rc never downgrades.

use std::cmp::Ordering;

use semver::Version;

use super::manifest::{Asset, Manifest};
use super::{InstallSource, ReleaseChannel, RpmManager};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    pub notes: String,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// macOS and the Windows installer: download, verify, install, relaunch.
    SelfUpdate(Asset),
    /// A Linux package: the line the user runs, and the package it fetches.
    Command { line: String, url: String },
}

/// `stable` carrying a prerelease is a publishing bug and counts as no stable release. Build
/// metadata never orders releases.
pub fn offer(
    channel: ReleaseChannel,
    current: &Version,
    stable: Option<&Manifest>,
    rc: Option<&Manifest>,
    source: InstallSource,
    rpm_manager: RpmManager,
) -> Option<Offer> {
    let stable = stable.filter(|m| m.version.pre.is_empty());
    let candidate = match source.package_channel().unwrap_or(channel) {
        ReleaseChannel::Stable => stable,
        ReleaseChannel::Rc => [stable, rc]
            .into_iter()
            .flatten()
            .max_by(|a, b| a.version.cmp_precedence(&b.version)),
    }?;
    if candidate.version.cmp_precedence(current) != Ordering::Greater {
        return None;
    }
    let asset = candidate.platforms.get(source.platform_key())?;
    Some(Offer {
        version: candidate.version.clone(),
        notes: candidate.notes.clone(),
        action: action(source, rpm_manager, asset)?,
    })
}

fn action(source: InstallSource, rpm_manager: RpmManager, asset: &Asset) -> Option<Action> {
    let url = asset.shell_url();
    let line = match source {
        InstallSource::MacApp | InstallSource::Nsis => {
            return Some(Action::SelfUpdate(asset.clone()));
        }
        InstallSource::Deb => format!(
            "curl -fLO {} && sudo apt install ./{}",
            url.as_deref()?,
            asset.file_name()?
        ),
        InstallSource::Rpm => match rpm_manager {
            RpmManager::Dnf => format!("sudo dnf upgrade {}", url.as_deref()?),
            RpmManager::Zypper => format!(
                "sudo zypper install --allow-unsigned-rpm {}",
                url.as_deref()?
            ),
        },
        InstallSource::Aur | InstallSource::AurRc => "paru -Syu".to_string(),
    };
    Some(Action::Command { line, url: url? })
}
