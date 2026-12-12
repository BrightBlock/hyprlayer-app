//! The release keychain (macOS): a keychain of its own holding the Developer ID identity, so codesign works from
//! an ssh session or a CI runner, where the login keychain stays locked. Every codesign names it with
//! `--keychain`, so it never goes on the user's search list. A run unlocks it and locks it again when it ends,
//! however it ends: on drop, and on SIGHUP, SIGINT or SIGTERM. Its password reaches `security` on stdin, never
//! in argv, where `ps` would show it.

use crate::cmd::Cmd;
use crate::config::Config;
use crate::ui;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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

pub fn is_locked(path: &Path) -> bool {
    !Cmd::new("security")
        .arg("show-keychain-info")
        .arg(path)
        .status()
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

/// The keychain a signal must lock before the process exits.
static OPEN: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The release keychain, unlocked while this lives.
pub struct Keychain {
    pub path: PathBuf,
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
        signals::install();
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.clone());
        unlock(&path, &config.keychain_password()?)?;
        Ok(Self { path })
    }
}

impl Drop for Keychain {
    fn drop(&mut self) {
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        lock(&self.path);
    }
}

/// Locks the open keychain, for a signal about to end the process.
#[cfg(unix)]
fn lock_open() {
    if let Some(path) = OPEN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        lock(&path);
    }
}

#[cfg(unix)]
mod signals {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Once;

    /// The write end of the self-pipe: a signal handler may only write(2), so a thread does the rest.
    static PIPE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(signal: libc::c_int) {
        let fd = PIPE.load(Ordering::Relaxed);
        let byte = signal as u8;
        // SAFETY: write(2) is async-signal-safe, and fd is the pipe opened in install.
        unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
    }

    pub fn install() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let mut fds = [0; 2];
            // SAFETY: fds has room for the two descriptors pipe(2) writes.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return;
            }
            PIPE.store(fds[1], Ordering::Relaxed);
            // SAFETY: fds[0] is a fresh descriptor this file now owns alone.
            let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
            std::thread::spawn(move || {
                let mut byte = [0u8; 1];
                if reader.read_exact(&mut byte).is_ok() {
                    super::lock_open();
                    crate::ui::fail(format!(
                        "stopped by signal {}: the release keychain is locked again",
                        byte[0]
                    ));
                    std::process::exit(128 + i32::from(byte[0]));
                }
            });
            [libc::SIGHUP, libc::SIGINT, libc::SIGTERM]
                .into_iter()
                .for_each(|signal| {
                    // SAFETY: on_signal only calls write(2), which is async-signal-safe.
                    unsafe {
                        libc::signal(
                            signal,
                            on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
                        )
                    };
                });
        });
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
}
