//! Which releases this device takes, at `<app_config_dir>/native-release-channel.json`, beside
//! `hosts.json`. Per device, never synced: a user can run rc on one machine and stable on another.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::InstallSource;

const FILE: &str = "native-release-channel.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Stable,
    Rc,
}

#[derive(Serialize, Deserialize)]
struct ChannelFile {
    channel: ReleaseChannel,
}

fn path(app_config_dir: &Path) -> PathBuf {
    app_config_dir.join(FILE)
}

/// A missing or unreadable file is the install source's default, so a fresh `aur-rc` install
/// starts on rc and everything else on stable.
pub fn load(app_config_dir: &Path, source: Option<InstallSource>) -> ReleaseChannel {
    let fallback = source.map_or(ReleaseChannel::Stable, InstallSource::default_channel);
    let path = path(app_config_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return fallback,
        Err(e) => {
            log::warn!(
                "cannot read {}; following {fallback:?}: {e}",
                path.display()
            );
            return fallback;
        }
    };
    serde_json::from_slice::<ChannelFile>(&bytes)
        .map(|file| file.channel)
        .unwrap_or_else(|e| {
            log::warn!(
                "{} is not valid; following {fallback:?}: {e}",
                path.display()
            );
            fallback
        })
}

/// Tmp-then-rename, as `hosts::save` does, so a crash never leaves half a file.
pub fn save(app_config_dir: &Path, channel: ReleaseChannel) -> std::io::Result<()> {
    std::fs::create_dir_all(app_config_dir)?;
    let path = path(app_config_dir);
    let json =
        serde_json::to_string_pretty(&ChannelFile { channel }).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), ReleaseChannel::Rc).unwrap();
        assert_eq!(
            load(dir.path(), Some(InstallSource::Nsis)),
            ReleaseChannel::Rc
        );
        let raw = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(raw.contains(r#""channel": "rc""#), "{raw}");

        save(dir.path(), ReleaseChannel::Stable).unwrap();
        assert_eq!(
            load(dir.path(), Some(InstallSource::AurRc)),
            ReleaseChannel::Stable
        );
    }

    #[test]
    fn a_missing_or_garbage_file_reads_as_the_source_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path(), None), ReleaseChannel::Stable);
        assert_eq!(
            load(dir.path(), Some(InstallSource::Deb)),
            ReleaseChannel::Stable
        );
        assert_eq!(
            load(dir.path(), Some(InstallSource::AurRc)),
            ReleaseChannel::Rc
        );

        for garbage in ["not json", r#"{"channel":"nightly"}"#, "{}", ""] {
            std::fs::write(dir.path().join(FILE), garbage).unwrap();
            assert_eq!(
                load(dir.path(), Some(InstallSource::AurRc)),
                ReleaseChannel::Rc,
                "{garbage:?}"
            );
            assert_eq!(
                load(dir.path(), Some(InstallSource::MacApp)),
                ReleaseChannel::Stable,
                "{garbage:?}"
            );
        }
    }
}
