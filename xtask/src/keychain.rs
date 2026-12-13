//! The release keychain (macOS): a keychain of its own holding the Developer ID identity, so codesign works from
//! an ssh session or a CI runner, where the login keychain stays locked. Every codesign names it with
//! `--keychain`, so it never goes on the user's search list. A run unlocks it and locks it again when it ends,
//! however it ends: on drop, and on SIGHUP, SIGINT or SIGTERM. Its password reaches `security` on stdin, never
//! in argv, where `ps` would show it.

use crate::cleanup::{on_exit, OnExit};
use crate::cmd::Cmd;
use crate::config::Config;
use crate::ui;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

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

/// Puts the search list back to `before` when the returned step drops or a signal stops the process, if it
/// changed meanwhile.
pub fn restore_search_list_after(before: Vec<String>) -> OnExit {
    on_exit("the keychain search list is as it was", move || {
        if search_list().is_ok_and(|now| now != before) {
            if let Err(e) = set_search_list(&before) {
                ui::warn(format!(
                    "could not put the keychain search list back: {e:#}"
                ));
            }
        }
    })
}

/// One `security` command whose arguments include `secret`, run through `security -i` on stdin.
pub fn interactive(args: &[&str], secret: &str) -> Result<()> {
    let quoted: Result<Vec<String>> = args
        .iter()
        .map(|a| match a.contains(['"', '\n', '\\']) {
            true => bail!("security -i cannot pass a value with a quote, backslash or newline"),
            false => Ok(format!("\"{a}\"")),
        })
        .collect();
    let what = args.first().copied().unwrap_or_default();
    Cmd::new("security")
        .arg("-i")
        .stdin(format!("{}\n", quoted?.join(" ")))
        .secret(secret)
        .read()
        .map(drop)
        .map_err(|e| anyhow::anyhow!("security {what} failed: {e:#}"))
}

pub fn unlock(path: &Path, password: &str) -> Result<()> {
    let path = path.to_string_lossy();
    interactive(&["unlock-keychain", "-p", password, &path], password)?;
    // Locks again after 6 hours idle or on sleep: a run killed by SIGKILL leaves it unlocked no longer.
    Cmd::new("security")
        .args(["set-keychain-settings", "-lut", "21600", &path])
        .read()
        .map(drop)
}

pub fn lock(path: &Path) {
    let _ = Cmd::new("security").arg("lock-keychain").arg(path).read();
}

/// Takes the release keychain off the search list, where an earlier release (Tauri's, or one killed
/// before its cleanup) can have left it. Returns whether it was there.
pub fn unlist(path: &Path) -> Result<bool> {
    let me = path.to_string_lossy().to_string();
    let list = search_list()?;
    if !list.contains(&me) {
        return Ok(false);
    }
    set_search_list(&list.into_iter().filter(|k| *k != me).collect::<Vec<_>>())?;
    Ok(true)
}

/// The release keychain, unlocked while this lives. It holds the in-use lock too, so a preflight or setup run
/// meanwhile leaves the keychain unlocked for it.
pub struct Keychain {
    _locks: OnExit,
    _in_use: Option<std::fs::File>,
}

fn in_use_path(config: &Config) -> PathBuf {
    config.cache.join("release-keychain.in-use")
}

/// Takes the in-use lock: shared, so a run holding it only tells the others it signs.
#[cfg(unix)]
fn hold_in_use(path: &Path, exclusive: bool) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(path.parent()?).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let how = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    } | libc::LOCK_NB;
    // SAFETY: flock(2) on a descriptor this File owns; closing it releases the lock.
    (unsafe { libc::flock(file.as_raw_fd(), how) } == 0).then_some(file)
}

#[cfg(not(unix))]
fn hold_in_use(_path: &Path, _exclusive: bool) -> Option<std::fs::File> {
    None
}

/// Whether a release, build or signing run has the keychain open now.
fn in_use(path: &Path) -> bool {
    cfg!(unix) && hold_in_use(path, true).is_none()
}

/// Locks the release keychain when the returned step drops or a signal stops the process, unless a run that
/// signs has it open then. For a check or a setup that unlocks it: whatever state it found, a keychain no run
/// is using stays locked, including one a killed run left unlocked.
pub fn relock_after(config: &Config) -> OnExit {
    let (keychain, marker) = (config.keychain.clone(), in_use_path(config));
    on_exit("the release keychain is locked again", move || {
        if !in_use(&marker) {
            lock(&keychain);
        }
    })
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
        if unlist(&path)? {
            ui::warn(format!(
                "took {} off the keychain search list, where an earlier run left it",
                path.display()
            ));
        }
        let in_use = hold_in_use(&in_use_path(config), false);
        let locks = {
            let path = path.clone();
            on_exit("the release keychain is locked again", move || lock(&path))
        };
        unlock(&path, &config.keychain_password()?)?;
        Ok(Self {
            _locks: locks,
            _in_use: in_use,
        })
    }
}
