use std::io::Read;
use std::path::{Path, PathBuf};

use crate::error::{CoreError, Result};

use super::HyprlayerRuntime;
use super::image_format::ImageFormat;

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

fn json_escaped(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_default()
        .to_string()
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

fn read_image(path: &Path) -> Result<SessionImageLookup> {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Ok(SessionImageLookup::Missing);
    };
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return Ok(SessionImageLookup::Missing);
    };
    if !meta.is_file() || !has_image_extension(&canonical) {
        return Ok(SessionImageLookup::Unsupported);
    }
    if meta.len() > MAX_SESSION_IMAGE_BYTES {
        return Ok(SessionImageLookup::TooLarge { bytes: meta.len() });
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let Ok(file) = std::fs::File::open(&canonical) else {
        return Ok(SessionImageLookup::Missing);
    };
    // The file can grow between the stat and the read.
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

impl SessionImageService<'_> {
    /// `path` is agent-written, so it is served only if the session's own log names it.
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
            let escaped = json_escaped(&path);
            let twice = json_escaped(&escaped);
            let needles = [path.as_str(), escaped.as_str(), twice.as_str()];
            if !db.session_log_mentions(&session_id, &needles)? {
                return Ok(SessionImageLookup::Unreferenced);
            }
            read_image(&resolve(&session.cwd, &path))
        })
        .await
    }
}
