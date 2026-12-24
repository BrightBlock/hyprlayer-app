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
    pub fn for_os(os: &str) -> Option<Self> {
        match os.trim() {
            "windows" => Some(Self::Windows),
            "linux" | "macos" | "freebsd" | "netbsd" | "openbsd" | "dragonfly" | "ios"
            | "android" | "solaris" | "illumos" => Some(Self::Unix),
            _ => None,
        }
    }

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
pub fn names_root(saved: &str, running: &str, style: Option<PathStyle>) -> bool {
    let saved = saved.trim();
    let running = running.trim();
    match style.or_else(|| PathStyle::of(running)) {
        Some(PathStyle::Windows) => names_windows_root(saved, running),
        _ => names_unix_root(saved, running),
    }
}

fn names_unix_root(saved: &str, running: &str) -> bool {
    let running_parts = unix_parts(running);
    match saved.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            running_parts.ends_with(&unix_parts(rest))
        }
        _ => {
            saved.starts_with('/') == running.starts_with('/') && unix_parts(saved) == running_parts
        }
    }
}

fn names_windows_root(saved: &str, running: &str) -> bool {
    let Some(running) = parse_windows_path(running) else {
        return false;
    };
    match saved.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(is_separator) => {
            let tail: Vec<String> = rest
                .split(is_separator)
                .filter(|part| !part.is_empty() && *part != ".")
                .map(fold_windows)
                .collect();
            running.tail.ends_with(&tail)
        }
        _ => parse_windows_path(saved).is_some_and(|saved| saved == running),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WindowsRoot {
    Drive(u8),
    Unc(String, String),
    Verbatim(String),
}

#[derive(Debug, PartialEq, Eq)]
struct WindowsPath {
    root: WindowsRoot,
    tail: Vec<String>,
}

fn parse_windows_path(raw: &str) -> Option<WindowsPath> {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return parse_verbatim_windows_path(rest);
    }
    if has_drive_root(raw) {
        let drive = raw.as_bytes()[0].to_ascii_lowercase();
        let tail = raw[3..]
            .split(is_separator)
            .filter(|part| !part.is_empty() && *part != ".")
            .map(fold_windows)
            .collect();
        return Some(WindowsPath {
            root: WindowsRoot::Drive(drive),
            tail,
        });
    }
    let after_unc = raw.strip_prefix(r"\\").or_else(|| raw.strip_prefix("//"))?;
    let mut segs = after_unc.split(is_separator);
    let server = segs
        .next()
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
    let share = segs
        .next()
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
    let tail = segs
        .filter(|part| !part.is_empty() && *part != ".")
        .map(fold_windows)
        .collect();
    Some(WindowsPath {
        root: WindowsRoot::Unc(fold_windows(server), fold_windows(share)),
        tail,
    })
}

fn parse_verbatim_windows_path(rest: &str) -> Option<WindowsPath> {
    if let Some(after_unc) = strip_ascii_prefix(rest, r"UNC\") {
        let after = after_unc.trim_end_matches('\\');
        let mut segs = after.split('\\');
        let server = segs
            .next()
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
        let share = segs
            .next()
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
        let tail = segs.map(fold_windows).collect();
        return Some(WindowsPath {
            root: WindowsRoot::Unc(fold_windows(server), fold_windows(share)),
            tail,
        });
    }
    if has_verbatim_drive_root(rest) {
        let drive = rest.as_bytes()[0].to_ascii_lowercase();
        let after = rest[3..].trim_end_matches('\\');
        let tail = if after.is_empty() {
            Vec::new()
        } else {
            after.split('\\').map(fold_windows).collect()
        };
        return Some(WindowsPath {
            root: WindowsRoot::Drive(drive),
            tail,
        });
    }
    let after = rest.trim_end_matches('\\');
    let mut segs = after.split('\\');
    let volume = segs.next().filter(|s| !s.is_empty())?;
    let tail = segs.map(fold_windows).collect();
    Some(WindowsPath {
        root: WindowsRoot::Verbatim(fold_windows(volume)),
        tail,
    })
}

fn has_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_separator(bytes[2] as char)
}

fn has_verbatim_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

fn names_a_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn fold_windows(part: &str) -> String {
    part.to_lowercase()
}

fn unix_parts(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}
