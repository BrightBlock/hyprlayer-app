use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{CoreError, Result};

use super::HyprlayerRuntime;
use super::image_format::ImageFormat;
use super::image_paths;

pub const MAX_SESSION_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

#[derive(Debug, Clone)]
pub enum SessionImageLookup {
    Found { format: ImageFormat, bytes: Vec<u8> },
    Missing,
    TooLarge { bytes: u64 },
    Unsupported,
    Unreferenced,
}

pub struct SessionImageService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn session_images(&self) -> SessionImageService<'_> {
        SessionImageService { runtime: self }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|join_err| Err(CoreError::Io(std::io::Error::other(join_err.to_string()))))
}

const LOG_PAGE: usize = 32;

fn needle(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.split(|c: char| !c.is_ascii_alphanumeric())
        .max_by_key(|run| run.len())
        .filter(|run| !run.is_empty())
        .or_else(|| name.rsplit('.').next())
        .unwrap_or(name)
}

fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn resolve(cwd: &str, path: &str) -> PathBuf {
    let given = Path::new(path);
    if given.is_absolute() {
        given.to_path_buf()
    } else {
        Path::new(cwd).join(given)
    }
}

fn names_in(value: &Value, path: &str, depth: u8) -> bool {
    match value {
        Value::String(text) => {
            image_paths::names(text, path)
                || (depth < 4
                    && nested(text).is_some_and(|inner| names_in(&inner, path, depth + 1)))
        }
        Value::Array(items) => items.iter().any(|item| names_in(item, path, depth)),
        Value::Object(fields) => fields.values().any(|field| names_in(field, path, depth)),
        _ => false,
    }
}

fn nested(text: &str) -> Option<Value> {
    let trimmed = text.trim_start();
    (trimmed.starts_with('{') || trimmed.starts_with('['))
        .then(|| serde_json::from_str(trimmed).ok())
        .flatten()
}

fn open_for_read(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn handle_path(file: &File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn handle_path(file: &File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes, a NUL-terminated path, into buf.
    let ok = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } != -1;
    let len = buf.iter().position(|b| *b == 0)?;
    ok.then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

#[cfg(windows)]
fn handle_path(file: &File) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 32768];
    // SAFETY: the handle is open for the life of file, and the call writes at most buf.len() UTF-16 units.
    let len = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    (len > 0 && len < buf.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    windows
)))]
fn handle_path(_file: &File) -> Option<PathBuf> {
    None
}

fn read_image(path: &Path) -> Result<SessionImageLookup> {
    let Ok(file) = open_for_read(path) else {
        return Ok(SessionImageLookup::Missing);
    };
    let Ok(meta) = file.metadata() else {
        return Ok(SessionImageLookup::Missing);
    };
    if !meta.file_type().is_file() {
        return Ok(SessionImageLookup::Unsupported);
    }
    if !handle_path(&file).is_some_and(|opened| has_image_extension(&opened)) {
        return Ok(SessionImageLookup::Unsupported);
    }
    if meta.len() > MAX_SESSION_IMAGE_BYTES {
        return Ok(SessionImageLookup::TooLarge { bytes: meta.len() });
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_SESSION_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(CoreError::Io)?;
    if bytes.len() as u64 > MAX_SESSION_IMAGE_BYTES {
        return Ok(SessionImageLookup::TooLarge {
            bytes: bytes.len() as u64,
        });
    }
    Ok(match ImageFormat::sniff(&bytes) {
        Some(format) => SessionImageLookup::Found { format, bytes },
        None => SessionImageLookup::Unsupported,
    })
}

fn named_in_log(db: &crate::store::Db, session_id: &str, path: &str) -> Result<bool> {
    let needle = needle(path);
    let mut after = i64::MIN;
    loop {
        let page = db.session_log_mentions(session_id, needle, after, LOG_PAGE)?;
        let named = page.iter().any(|(_, payload)| {
            serde_json::from_str::<Value>(payload).is_ok_and(|event| names_in(&event, path, 0))
        });
        match (named, page.last()) {
            (true, _) => return Ok(true),
            (false, Some((seq, _))) if page.len() == LOG_PAGE => after = *seq,
            _ => return Ok(false),
        }
    }
}

impl SessionImageService<'_> {
    pub async fn read(&self, session_id: String, path: String) -> Result<SessionImageLookup> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        let db = self.runtime.db.clone();
        blocking(move || {
            let session =
                db.get_session(&session_id)?
                    .ok_or_else(|| CoreError::SessionNotFound {
                        session_id: session_id.clone(),
                    })?;
            if path.is_empty() || !has_image_extension(Path::new(&path)) {
                return Ok(SessionImageLookup::Unsupported);
            }
            let named = named_in_log(&db, &session_id, &path)?;
            if !named {
                return Ok(SessionImageLookup::Unreferenced);
            }
            read_image(&resolve(&session.cwd, &path))
        })
        .await
    }
}
