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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStyle {
    Unix,
    Windows,
}

impl PathStyle {
    pub fn of(full: &str) -> Option<Self> {
        let full = full.trim();
        // WHY: a Windows server reports its own paths with `\`, so `//` here is a Unix root.
        if has_drive_root(full) || full.starts_with(r"\\") {
            Some(Self::Windows)
        } else {
            full.starts_with('/').then_some(Self::Unix)
        }
    }

    fn separates(self, c: char) -> bool {
        c == '/' || (self == Self::Windows && c == '\\')
    }

    fn is_absolute(self, raw: &str) -> bool {
        match self {
            Self::Unix => raw.starts_with('/'),
            Self::Windows => has_drive_root(raw) || raw.starts_with(r"\\") || raw.starts_with("//"),
        }
    }
}

/// WHY: mirrors `full_path` on a server of `style`, which the client reads off a path that server
/// reported; with no style known, any server's form passes and the server's save check decides.
pub fn is_full_path(raw: &str, style: Option<PathStyle>) -> bool {
    let raw = raw.trim();
    match style {
        None => [PathStyle::Unix, PathStyle::Windows]
            .into_iter()
            .any(|style| is_full_path(raw, Some(style))),
        Some(style) => {
            raw.is_empty()
                || match raw.strip_prefix('~') {
                    Some(rest) if rest.is_empty() || rest.starts_with(|c| style.separates(c)) => {
                        // WHY: on Windows a part shaped `X:` is a drive, which replaces the home it follows.
                        style == PathStyle::Unix
                            || !rest.split(|c| style.separates(c)).any(names_a_drive)
                    }
                    _ => style.is_absolute(raw),
                }
        }
    }
}

/// WHY: a saved location the server cannot use opens its default, as `worktree_root` does.
pub fn in_effect(saved: Option<&str>, style: Option<PathStyle>) -> Option<&str> {
    saved
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_full_path(s, style))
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
            running.ends_with(&parts(rest))
        }
        _ => parts(saved) == running,
    }
}

fn has_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_separator(bytes[2] as char)
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

fn names_a_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parts(path: &str) -> Vec<&str> {
    path.split(is_separator)
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}
