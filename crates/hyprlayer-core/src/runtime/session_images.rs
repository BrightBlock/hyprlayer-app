use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{CoreError, Result};

use super::HyprlayerRuntime;
use super::image_format::ImageFormat;
use super::image_paths;
use super::image_scale::{self, DecodeBudget, ImageFit, ScaleError};

static SCALES: DecodeBudget = DecodeBudget::new(2);

pub const MAX_SESSION_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

#[derive(Debug, Clone)]
pub enum SessionImageLookup {
    Found {
        format: ImageFormat,
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    Missing,
    TooLarge {
        bytes: u64,
    },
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
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

fn read_image(path: &Path) -> Result<SessionImageLookup> {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Ok(SessionImageLookup::Missing);
    };
    if !has_image_extension(&canonical) {
        return Ok(SessionImageLookup::Unsupported);
    }
    let Ok(file) = open_for_read(&canonical) else {
        return Ok(SessionImageLookup::Missing);
    };
    let Ok(meta) = file.metadata() else {
        return Ok(SessionImageLookup::Missing);
    };
    if !meta.file_type().is_file() {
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
        Some(format) => SessionImageLookup::Found {
            format,
            bytes,
            width: 0,
            height: 0,
        },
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
    pub async fn read(
        &self,
        session_id: String,
        path: String,
        fit: Option<ImageFit>,
    ) -> Result<SessionImageLookup> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        let db = self.runtime.db.clone();
        let lookup = blocking(move || {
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
        .await?;
        match lookup {
            SessionImageLookup::Found { format, bytes, .. } => match fit {
                Some(fit) => sized(format, bytes, fit).await,
                None => Ok(original(format, bytes)),
            },
            other => Ok(other),
        }
    }
}

fn original(format: ImageFormat, bytes: Vec<u8>) -> SessionImageLookup {
    let (width, height) = image_scale::header(&bytes, ImageFit::FULL)
        .map_or((0, 0), |head| (head.width, head.height));
    SessionImageLookup::Found {
        format,
        bytes,
        width,
        height,
    }
}

const LOSSY_QUALITY: u8 = 90;

fn riff_chunks(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 12usize;
    std::iter::from_fn(move || {
        let head = bytes.get(at..at + 8)?;
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        at = at.checked_add(8 + size + size % 2)?;
        Some(&head[..4])
    })
    .take(64)
}

fn lossy(format: ImageFormat, bytes: &[u8]) -> bool {
    match format {
        ImageFormat::Jpeg => true,
        ImageFormat::Webp => {
            let chunks: Vec<&[u8]> = riff_chunks(bytes).collect();
            chunks.contains(&&b"VP8 "[..]) && !chunks.contains(&&b"ALPH"[..])
        }
        ImageFormat::Png | ImageFormat::Gif => false,
    }
}

async fn sized(format: ImageFormat, bytes: Vec<u8>, fit: ImageFit) -> Result<SessionImageLookup> {
    let head = match image_scale::header(&bytes, fit) {
        Ok(head) => head,
        Err(ScaleError::TooLarge) => {
            return Ok(SessionImageLookup::TooLarge {
                bytes: bytes.len() as u64,
            });
        }
        Err(ScaleError::Undecodable) => return Ok(SessionImageLookup::Unsupported),
    };
    if head.fits_as_is() && bytes.len() as u64 <= head.output_bytes() {
        return Ok(SessionImageLookup::Found {
            format,
            bytes,
            width: head.width,
            height: head.height,
        });
    }
    let source_bytes = bytes.len() as u64;
    let as_jpeg = lossy(format, &bytes);
    let Some(_permit) = SCALES.acquire_with(&head, head.output_bytes()).await else {
        return Ok(SessionImageLookup::TooLarge {
            bytes: bytes.len() as u64,
        });
    };
    let encoded = blocking(move || {
        Ok(
            image_scale::scale_image(&bytes, &head).and_then(|image| match as_jpeg {
                true => image_scale::encode_jpeg(&image, LOSSY_QUALITY),
                false => image_scale::encode_png(&image.into_rgba8()),
            }),
        )
    })
    .await?;
    Ok(match encoded {
        Ok(data) => SessionImageLookup::Found {
            format: match as_jpeg {
                true => ImageFormat::Jpeg,
                false => ImageFormat::Png,
            },
            bytes: data,
            width: head.width,
            height: head.height,
        },
        Err(ScaleError::TooLarge) => SessionImageLookup::TooLarge {
            bytes: source_bytes,
        },
        Err(ScaleError::Undecodable) => SessionImageLookup::Unsupported,
    })
}
