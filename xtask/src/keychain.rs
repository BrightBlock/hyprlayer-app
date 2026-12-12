//! The release keychain (macOS): a keychain of its own holding the Developer ID identity, so codesign works from
//! an ssh session or a CI runner, where the login keychain stays locked. Opened for one run: unlocked with its
//! own password, put on the user's search list (Tauri's codesign looks only there), and on drop locked and
//! taken off the list again.

use crate::cmd::Cmd;
use crate::config::Config;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

pub struct Keychain {
    pub path: PathBuf,
    listed_by_us: bool,
}

/// The user's keychain search list.
pub fn search_list() -> Result<Vec<String>> {
    Ok(Cmd::new("security")
        .args(["list-keychains", "-d", "user"])
        .read()?
        .lines()
        .map(|l| l.trim().trim_matches('"').to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

pub fn set_search_list(list: &[String]) -> Result<()> {
    Cmd::new("security")
        .args(["list-keychains", "-d", "user", "-s"])
        .args(list)
        .read()
        .map(drop)
}

pub fn unlock(path: &Path, password: &str) -> Result<()> {
    // -p is visible to this Mac's own users for a moment; security(1) has no other non-interactive way.
    Cmd::new("security")
        .args(["unlock-keychain", "-p", password])
        .arg(path)
        .secret(password)
        .read()?;
    // Locks again after 6 hours idle or on sleep, so a run that dies leaves it unlocked no longer than that.
    Cmd::new("security")
        .args(["set-keychain-settings", "-lut", "21600"])
        .arg(path)
        .read()
        .map(drop)
}

impl Keychain {
    pub fn open(config: &Config) -> Result<Self> {
        let path = config.keychain.clone();
        if !path.exists() {
            bail!(
                "no release keychain at {}: run `cargo xtask setup-mac-signing` once on this Mac",
                path.display()
            );
        }
        unlock(&path, &config.keychain_password()?)?;
        let list = search_list()?;
        let me = path.to_string_lossy().to_string();
        let listed_by_us = !list.contains(&me);
        if listed_by_us {
            set_search_list(&std::iter::once(me).chain(list).collect::<Vec<_>>())?;
        }
        Ok(Self { path, listed_by_us })
    }
}

impl Drop for Keychain {
    /// Takes only this keychain off the list, so anything else changed on it meanwhile stays.
    fn drop(&mut self) {
        let me = self.path.to_string_lossy().to_string();
        if self.listed_by_us {
            if let Ok(list) = search_list() {
                let _ = set_search_list(&list.into_iter().filter(|k| *k != me).collect::<Vec<_>>());
            }
        }
        let _ = Cmd::new("security")
            .arg("lock-keychain")
            .arg(&self.path)
            .read();
    }
}
