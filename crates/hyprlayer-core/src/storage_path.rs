//! The Storage settings' paths: where worktrees and cloned projects live on the server.

use std::path::{Path, PathBuf};

use crate::repos::expand_user_path;

/// The worktree root a server opens with: the setting with `~` expanded against the server's
/// home, else the default.
pub fn worktree_root(setting: Option<&str>, home: &Path, default: &Path) -> PathBuf {
    setting
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| expand_user_path(s, Some(home)))
        .unwrap_or_else(|| default.to_path_buf())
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
    raw.is_empty()
        || raw == "~"
        || raw.starts_with("~/")
        || raw.starts_with("~\\")
        || raw.starts_with('/')
        || raw.starts_with("\\\\")
        || drive
}

/// The saved path names the root a running server opened with.
///
/// `~` is the server's home, which a client cannot see, so `~/rest` matches any root ending in
/// `/rest` and a bare `~` matches any root.
pub fn names_root(saved: &str, running: &str) -> bool {
    let saved = trim_end_separators(saved.trim());
    let running = trim_end_separators(running.trim());
    match saved.strip_prefix('~') {
        Some("") => true,
        Some(rest) if rest.starts_with(is_separator) => same_tail(running, rest),
        _ => saved == running,
    }
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

fn trim_end_separators(path: &str) -> &str {
    match path.trim_end_matches(is_separator) {
        "" => path,
        trimmed => trimmed,
    }
}

/// `running` ends with `tail` (which starts with a separator), separators compared loosely.
fn same_tail(running: &str, tail: &str) -> bool {
    let normal = |s: &str| s.replace('\\', "/");
    let (running, tail) = (normal(running), normal(tail));
    running.len() > tail.len() && running.ends_with(&tail)
}
