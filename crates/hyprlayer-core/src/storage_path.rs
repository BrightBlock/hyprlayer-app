//! The Storage settings' paths: where worktrees and cloned projects live on the server.

use std::path::{Path, PathBuf};

use crate::error::{CoreError, Result};
use crate::repos::expand_user_path;
use crate::settings::AppSettings;

/// The worktree root a server opens with: the setting with `~` expanded against the server's
/// home, else the default.
pub fn worktree_root(setting: Option<&str>, home: &Path, default: &Path) -> PathBuf {
    setting
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| {
            full_path(s, home)
                .inspect_err(|e| tracing::warn!("worktree location not used, the default is: {e}"))
                .ok()
        })
        .unwrap_or_else(|| default.to_path_buf())
}

pub fn full_path(raw: &str, home: &Path) -> Result<PathBuf> {
    Some(expand_user_path(raw, Some(home))?)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| CoreError::StoragePathInvalid {
            path: raw.to_string(),
        })
}

/// WHY: refuses only a location that changed, so a stored one an older server accepted never blocks other saves.
pub fn check_changed(before: &AppSettings, next: &AppSettings, home: &Path) -> Result<()> {
    [
        (&before.worktree_root, &next.worktree_root),
        (&before.repos_root, &next.repos_root),
    ]
    .into_iter()
    .filter(|(was, now)| was != now)
    .filter_map(|(_, now)| now.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .try_for_each(|raw| full_path(raw, home).map(|_| ()))
}

/// A storage path the server can use as typed: absolute, `~`, `~/…`, or a Windows drive or UNC
/// path. Blank is the default and also valid. The client cannot see the server's platform, so
/// every form is accepted on every client.
pub fn is_full_path(raw: &str) -> bool {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_separator(bytes[2] as char);
    let home_parts = raw
        .strip_prefix('~')
        .is_none_or(|rest| !rest.split(is_separator).any(names_a_drive));
    home_parts
        && (raw.is_empty()
            || raw == "~"
            || raw.starts_with("~/")
            || raw.starts_with("~\\")
            || raw.starts_with('/')
            || raw.starts_with("\\\\")
            || drive)
}

/// The saved path names the root a running server opened with.
///
/// `~` is the server's home, which a client cannot see, so `~/rest` matches any root ending in
/// `/rest` and a bare `~` matches any root.
pub fn names_root(saved: &str, running: &str) -> bool {
    let saved = saved.trim();
    let running = parts(running.trim());
    match saved.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(is_separator) => {
            let tail = parts(rest);
            running.len() > tail.len() && running.ends_with(&tail)
        }
        _ => parts(saved) == running,
    }
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// WHY: a part shaped `X:` is a Windows drive prefix, which would replace the home it follows.
fn names_a_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parts(path: &str) -> Vec<&str> {
    path.split(is_separator)
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}
