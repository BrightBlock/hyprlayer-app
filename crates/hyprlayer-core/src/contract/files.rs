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

const IMAGE_EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

pub fn is_image_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    IMAGE_EXTENSIONS.iter().any(|ext| {
        name.len() > ext.len()
            && name
                .get(name.len() - ext.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(ext))
    })
}

fn mtime_ms(path: &Path) -> Option<f64> {
    Some(
        std::fs::metadata(path)
            .ok()?
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as f64,
    )
}

pub fn recent_jsonl(dir: &Path, max_depth: usize, cutoff_ms: f64) -> Vec<(PathBuf, f64)> {
    fn walk(dir: &Path, depth: usize, cutoff: f64, out: &mut Vec<(PathBuf, f64)>) {
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                walk(&path, depth - 1, cutoff, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Some(m) = mtime_ms(&path)
                && m >= cutoff
            {
                out.push((path, m));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, max_depth, cutoff_ms, &mut out);
    out
}
