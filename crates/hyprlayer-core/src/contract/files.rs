use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{SystemTime, UNIX_EPOCH};

use notify::EventKind;
use notify::event::{AccessKind, AccessMode};

use crate::error::CoreError;

pub fn join_under(dir: &Path, word: &str) -> Option<PathBuf> {
    let path = Path::new(word);
    match path.components().next() {
        // WHY: Windows' join drops `dir` for `C:x`, which is relative to C:'s own current folder.
        Some(Component::Prefix(prefix)) if !path.has_root() => (drive(prefix.kind()).is_some()
            && drive(prefix.kind()) == dir_drive(dir))
        .then(|| dir.join(path.components().skip(1).collect::<PathBuf>())),
        _ => Some(dir.join(path)),
    }
}

fn drive(prefix: Prefix<'_>) -> Option<u8> {
    match prefix {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter.to_ascii_uppercase()),
        _ => None,
    }
}

fn dir_drive(dir: &Path) -> Option<u8> {
    match dir.components().next() {
        Some(Component::Prefix(prefix)) => drive(prefix.kind()),
        _ => None,
    }
}

pub(crate) fn mtime_ms_from(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub(crate) fn signals_change(kind: &EventKind) -> bool {
    !matches!(
        kind,
        EventKind::Access(
            AccessKind::Open(_) | AccessKind::Read | AccessKind::Close(AccessMode::Read)
        )
    )
}

pub(crate) fn notify_to_core(err: notify::Error) -> CoreError {
    CoreError::Io(std::io::Error::other(err))
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}
