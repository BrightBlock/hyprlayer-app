use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{CoreError, Result};

use super::HyprlayerRuntime;
use super::attachments;
use super::image_format::ImageFormat;
use super::image_paths;
use super::image_scale::{self, DecodeBudget, ImageFit, ImageHold, ScaleError};

static SCALES: DecodeBudget = DecodeBudget::new(2);

pub const MAX_SESSION_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

#[derive(Debug)]
pub enum SessionImageLookup {
    Found {
        format: ImageFormat,
        bytes: Vec<u8>,
        width: u32,
        height: u32,
        hold: ImageHold,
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

fn attached_in(event: &Value, path: &str) -> bool {
    event["kind"] == "userMessage"
        && event["text"]
            .as_str()
            .is_some_and(|text| crate::pipeline::attached_docs(text).any(|doc| doc == path))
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

enum Opened {
    Answered(SessionImageLookup),
    File(File, u64),
}

fn open_image(path: &Path) -> Opened {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    if !has_image_extension(&canonical) {
        return Opened::Answered(SessionImageLookup::Unsupported);
    }
    let Ok(file) = open_for_read(&canonical) else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    let Ok(meta) = file.metadata() else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    match (meta.file_type().is_file(), meta.len()) {
        (false, _) => Opened::Answered(SessionImageLookup::Unsupported),
        (true, len) if len > MAX_SESSION_IMAGE_BYTES => {
            Opened::Answered(SessionImageLookup::TooLarge { bytes: len })
        }
        (true, len) => Opened::File(file, len),
    }
}

async fn read_held(file: File, len: u64) -> Result<(File, Vec<u8>)> {
    blocking(move || {
        let mut file = file;
        file.rewind().map_err(CoreError::Io)?;
        let mut bytes = Vec::with_capacity(len as usize);
        (&mut file)
            .take(len)
            .read_to_end(&mut bytes)
            .map_err(CoreError::Io)?;
        Ok((file, bytes))
    })
    .await
}

const PERCENT_ESCAPE: &str = "%";

fn named_in_log(db: &crate::store::Db, session_id: &str, path: &str) -> Result<bool> {
    Ok(named_with(db, session_id, path, needle(path))?
        || named_with(db, session_id, path, PERCENT_ESCAPE)?)
}

fn named_with(db: &crate::store::Db, session_id: &str, path: &str, needle: &str) -> Result<bool> {
    let mut after = i64::MIN;
    loop {
        let page = db.session_log_mentions(session_id, needle, after, LOG_PAGE)?;
        let named = page.iter().any(|(_, payload)| {
            serde_json::from_str::<Value>(payload)
                .is_ok_and(|event| attached_in(&event, path) || names_in(&event, path, 0))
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
        let opened = blocking(move || {
            let session =
                db.get_session(&session_id)?
                    .ok_or_else(|| CoreError::SessionNotFound {
                        session_id: session_id.clone(),
                    })?;
            if path.is_empty() || !has_image_extension(Path::new(&path)) {
                return Ok(Opened::Answered(SessionImageLookup::Unsupported));
            }
            let resolved = resolve(&session.cwd, &path);
            let stored = db
                .get_workstream(&session.workstream_id)?
                .is_some_and(|ws| attachments::is_stored_attachment(&ws.worktree_path, &resolved));
            if !stored && !named_in_log(&db, &session_id, &path)? {
                return Ok(Opened::Answered(SessionImageLookup::Unreferenced));
            }
            Ok(open_image(&resolved))
        })
        .await?;
        let (file, len) = match opened {
            Opened::Answered(lookup) => return Ok(lookup),
            Opened::File(file, len) => (file, len),
        };
        let Some(hold) = SCALES.hold(len).await else {
            return Ok(SessionImageLookup::TooLarge { bytes: len });
        };
        let (file, bytes) = read_held(file, len).await?;
        let Some(format) = ImageFormat::sniff(&bytes) else {
            return Ok(SessionImageLookup::Unsupported);
        };
        match fit {
            Some(fit) => sized(format, file, bytes, hold, fit).await,
            None => Ok(original(format, bytes, hold)),
        }
    }
}

fn original(format: ImageFormat, bytes: Vec<u8>, hold: ImageHold) -> SessionImageLookup {
    match image_scale::dimensions(&bytes) {
        Ok((width, height)) => SessionImageLookup::Found {
            format,
            bytes,
            width,
            height,
            hold,
        },
        Err(error) => refused(error, bytes.len() as u64),
    }
}

fn passes_through(format: ImageFormat) -> bool {
    matches!(format, ImageFormat::Png | ImageFormat::Jpeg)
}

const LOSSY_QUALITY: u8 = 90;

fn lossy(format: ImageFormat) -> bool {
    format == ImageFormat::Jpeg
}

fn refused(error: ScaleError, source_bytes: u64) -> SessionImageLookup {
    match error {
        ScaleError::TooLarge => SessionImageLookup::TooLarge {
            bytes: source_bytes,
        },
        ScaleError::Undecodable => SessionImageLookup::Unsupported,
    }
}

async fn sized(
    format: ImageFormat,
    file: File,
    bytes: Vec<u8>,
    hold: ImageHold,
    fit: ImageFit,
) -> Result<SessionImageLookup> {
    let source_bytes = bytes.len() as u64;
    let head = match image_scale::header(&bytes, fit, source_bytes) {
        Ok(head) => head,
        Err(error) => return Ok(refused(error, source_bytes)),
    };
    if passes_through(format) && head.fits_as_is() && source_bytes <= head.output_bytes() {
        return Ok(SessionImageLookup::Found {
            format,
            bytes,
            width: head.width,
            height: head.height,
            hold: hold.keep(source_bytes),
        });
    }
    let as_jpeg = lossy(format);
    let head = match head.encoding(as_jpeg) {
        Ok(head) => head,
        Err(error) => return Ok(refused(error, source_bytes)),
    };
    let answer = head.answer_bytes(as_jpeg).max(source_bytes);
    let hold = hold.hold_only(source_bytes);
    let extra = answer - hold.transfer_bytes().min(answer);
    let more = SCALES
        .try_transfer(extra)
        .zip(SCALES.try_memory(head.peak_bytes()));
    let (bytes, head, hold) = match more {
        Some((transfer, memory)) => {
            let mut hold = hold;
            hold.add_transfer(transfer);
            hold.add_memory(memory);
            (bytes, head, hold)
        }
        None => {
            drop((bytes, hold));
            let Some(all) = SCALES.hold_answer(answer, head.reservation()).await else {
                return Ok(refused(ScaleError::TooLarge, source_bytes));
            };
            let (_, bytes) = read_held(file, source_bytes).await?;
            match image_scale::header(&bytes, fit, source_bytes)
                .and_then(|again| again.encoding(as_jpeg))
            {
                Ok(again) if again.reservation() <= head.reservation() => (bytes, again, all),
                Ok(_) => return Ok(refused(ScaleError::TooLarge, source_bytes)),
                Err(error) => return Ok(refused(error, source_bytes)),
            }
        }
    };
    let Some(running) = SCALES.running_for(head.peak_bytes()).await else {
        return Ok(refused(ScaleError::TooLarge, source_bytes));
    };
    let (encoded, hold) = blocking(move || {
        let encoded = image_scale::scale_image(&bytes, &head).and_then(|image| match as_jpeg {
            true => image_scale::encode_jpeg(image, LOSSY_QUALITY),
            false => image_scale::encode_png(image.into_rgba8()),
        });
        drop((bytes, running));
        Ok((encoded, hold))
    })
    .await?;
    Ok(match encoded {
        Ok(data) => SessionImageLookup::Found {
            format: match as_jpeg {
                true => ImageFormat::Jpeg,
                false => ImageFormat::Png,
            },
            hold: hold.keep(data.len() as u64),
            bytes: data,
            width: head.width,
            height: head.height,
        },
        Err(error) => refused(error, source_bytes),
    })
}
