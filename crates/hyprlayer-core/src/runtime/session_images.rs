use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hyprlayer_models::ClientRef;
use serde_json::Value;

use crate::error::{CoreError, Result};
use crate::pipeline;

use super::HyprlayerRuntime;
use super::image_format::ImageFormat;
use super::image_paths;
use super::image_scale::{self, DecodeBudget, ImageFit, ImageHold, ScaleError};
use super::lead_dirs;
use super::tool_images::{self, Homes, Kept, Wanted};

pub(super) static SCALES: DecodeBudget = DecodeBudget::new(2);

pub const MAX_SESSION_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

const MAX_KEPT_BYTES: u64 = 4 * MAX_SESSION_IMAGE_BYTES;
const LATE_POLL: Duration = Duration::from_millis(50);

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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reference {
    Legacy,
    Recorded,
}

fn reference_in(event: &Value, path: &str) -> Option<Reference> {
    let attached = event["attachments"]
        .as_array()
        .is_some_and(|docs| docs.iter().any(|doc| doc == path));
    if attached || names_in(event, path, 0) {
        return Some(Reference::Recorded);
    }
    legacy_attached(event, path).then_some(Reference::Legacy)
}

fn legacy_attached(event: &Value, path: &str) -> bool {
    let by_agent = event["author"]["clientId"]
        .as_str()
        .is_some_and(|id| id.starts_with(ClientRef::AGENT_PREFIX));
    event["kind"] == "userMessage"
        && event.get("attachments").is_none()
        && !event["promptName"]
            .as_str()
            .is_some_and(pipeline::is_system_prompt)
        && !by_agent
        && event["text"]
            .as_str()
            .and_then(pipeline::legacy_docs)
            .is_some_and(|(_, docs)| docs.contains(&path))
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

fn store_dir(worktree: &str) -> Option<PathBuf> {
    std::fs::canonicalize(Path::new(worktree).join(".hyprlayer").join("attachments")).ok()
}

fn stored_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 9
        && bytes[..8]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && bytes[8] == b'-'
}

fn in_store(store: &Path, canonical: &Path) -> bool {
    canonical.parent() == Some(store)
        && canonical
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(stored_name)
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len()
        && a.modified().ok() == b.modified().ok()
        && a.created().ok() == b.created().ok()
}

#[cfg(unix)]
fn linked_elsewhere(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
fn linked_elsewhere(_meta: &std::fs::Metadata) -> bool {
    false
}

fn still_at(named: &Path, canonical: &Path, opened: &std::fs::Metadata, follow: bool) -> bool {
    let now = match follow {
        true => std::fs::metadata(named),
        false => std::fs::symlink_metadata(named),
    };
    std::fs::canonicalize(canonical).is_ok_and(|now| now == canonical)
        && now.is_ok_and(|now| same_file(&now, opened))
}

fn open_image(path: &Path, store: Option<&Path>) -> Opened {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    if !has_image_extension(&canonical) {
        return Opened::Answered(SessionImageLookup::Unsupported);
    }
    if store.is_some_and(|store| !in_store(store, &canonical)) {
        return Opened::Answered(SessionImageLookup::Unreferenced);
    }
    let Ok(file) = open_for_read(&canonical) else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    let Ok(meta) = file.metadata() else {
        return Opened::Answered(SessionImageLookup::Missing);
    };
    if !still_at(path, &canonical, &meta, store.is_none()) {
        return Opened::Answered(SessionImageLookup::Missing);
    }
    if store.is_some() && linked_elsewhere(&meta) {
        return Opened::Answered(SessionImageLookup::Unreferenced);
    }
    match (meta.file_type().is_file(), meta.len()) {
        (false, _) => Opened::Answered(SessionImageLookup::Unsupported),
        (true, len) if len > MAX_SESSION_IMAGE_BYTES => {
            Opened::Answered(SessionImageLookup::TooLarge { bytes: len })
        }
        (true, len) => Opened::File(file, len),
    }
}

enum Source {
    File(File, u64),
    Kept(Kept),
}

impl Source {
    async fn read(self) -> Result<(Self, Vec<u8>)> {
        blocking(move || match self {
            Self::File(mut file, len) => {
                file.rewind().map_err(CoreError::Io)?;
                let mut bytes = Vec::with_capacity(len as usize);
                (&mut file)
                    .take(len)
                    .read_to_end(&mut bytes)
                    .map_err(CoreError::Io)?;
                Ok((Self::File(file, len), bytes))
            }
            Self::Kept(kept) => match kept.read() {
                Some(bytes) => Ok((Self::Kept(kept), bytes)),
                None => Err(CoreError::Io(std::io::ErrorKind::NotFound.into())),
            },
        })
        .await
    }
}

const PERCENT_ESCAPE: &str = "%";

fn referenced_in_log(
    db: &crate::store::Db,
    session_id: &str,
    path: &str,
) -> Result<Option<Reference>> {
    let by_name = referenced_with(db, session_id, path, needle(path))?;
    if by_name == Some(Reference::Recorded) {
        return Ok(by_name);
    }
    Ok(by_name.max(referenced_with(db, session_id, path, PERCENT_ESCAPE)?))
}

fn referenced_with(
    db: &crate::store::Db,
    session_id: &str,
    path: &str,
    needle: &str,
) -> Result<Option<Reference>> {
    let mut after = i64::MIN;
    let mut found = None;
    loop {
        let page = db.session_log_mentions(session_id, needle, after, LOG_PAGE)?;
        found = page
            .iter()
            .filter_map(|row| serde_json::from_str::<Value>(&row.payload).ok())
            .filter_map(|event| reference_in(&event, path))
            .fold(found, |best, reference| best.max(Some(reference)));
        match (found, page.last()) {
            (Some(Reference::Recorded), _) => return Ok(found),
            (_, Some(last)) if page.len() == LOG_PAGE => after = last.seq,
            _ => return Ok(found),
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
        let pending = self
            .runtime
            .session_actors
            .sent_docs
            .holds(&session_id, &path);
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
            let reference = match pending {
                true => Some(Reference::Recorded),
                false => referenced_in_log(&db, &session_id, &path)?,
            };
            let store = match reference {
                None => return Ok(Opened::Answered(SessionImageLookup::Unreferenced)),
                Some(Reference::Recorded) => None,
                Some(Reference::Legacy) => match db
                    .get_workstream(&session.workstream_id)?
                    .and_then(|ws| store_dir(&ws.worktree_path))
                {
                    Some(store) => Some(store),
                    None => return Ok(Opened::Answered(SessionImageLookup::Unreferenced)),
                },
            };
            Ok(open_image(&resolved, store.as_deref()))
        })
        .await?;
        match opened {
            Opened::Answered(lookup) => Ok(lookup),
            Opened::File(file, len) => from_file(file, len, fit).await,
        }
    }

    pub async fn read_tool(
        &self,
        session_id: String,
        tool_use_id: String,
        path: Option<String>,
        fit: Option<ImageFit>,
    ) -> Result<SessionImageLookup> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        let Some(wanted) = self.wanted(session_id, tool_use_id, path).await? else {
            return Ok(SessionImageLookup::Unreferenced);
        };
        if fit.is_none()
            && let Some(file) = file_as_read(&wanted).await
        {
            return Ok(file);
        }
        let Some(kept) = kept_of(wanted).await? else {
            return Ok(SessionImageLookup::Missing);
        };
        let cost = kept.cost();
        let hold = match cost <= MAX_KEPT_BYTES {
            true => SCALES.hold(cost).await,
            false => None,
        };
        let Some(hold) = hold else {
            return Ok(SessionImageLookup::TooLarge { bytes: 0 });
        };
        let Ok((source, bytes)) = Source::Kept(kept).read().await else {
            return Ok(SessionImageLookup::Missing);
        };
        let len = bytes.len() as u64;
        match len <= MAX_SESSION_IMAGE_BYTES {
            true => fitted(source, bytes, hold.hold_source(len), fit).await,
            false => Ok(SessionImageLookup::TooLarge { bytes: len }),
        }
    }

    async fn wanted(
        &self,
        session_id: String,
        call: String,
        path: Option<String>,
    ) -> Result<Option<Wanted>> {
        let db = self.runtime.db.clone();
        let paths = &self.runtime.paths;
        let homes = Homes {
            claude: paths.claude_config_dir.clone(),
            codex: vec![
                lead_dirs::codex_home(&paths.app_data_dir, &session_id),
                lead_dirs::codex_sign_in_home(&paths.app_data_dir),
                paths.codex_home.clone(),
            ],
            opencode_db: paths.app_data_dir.join("opencode/opencode/opencode.db"),
        };
        blocking(move || {
            let session =
                db.get_session(&session_id)?
                    .ok_or_else(|| CoreError::SessionNotFound {
                        session_id: session_id.clone(),
                    })?;
            if !tool_images::is_call_id(&call) {
                return Ok(None);
            }
            let Some(read) = read_call_in_log(&db, &session_id, &call, path.as_deref())? else {
                return Ok(None);
            };
            let mut harness_sessions = db.harness_sessions(&session_id)?;
            harness_sessions
                .extend((session.provider_session_id).filter(|id| !harness_sessions.contains(id)));
            harness_sessions.retain(|id| tool_images::is_id(id));
            Ok(Some(Wanted {
                call,
                read,
                harness: session.harness,
                harness_sessions,
                cwd: session.cwd,
                homes,
            }))
        })
        .await
    }
}

fn read_call_in_log(
    db: &crate::store::Db,
    session_id: &str,
    call: &str,
    path: Option<&str>,
) -> Result<Option<tool_images::ReadCall>> {
    let mut after = i64::MIN;
    let mut read: Option<tool_images::ReadCall> = None;
    loop {
        let page = db.session_log_mentions(session_id, call, after, LOG_PAGE)?;
        for row in &page {
            let Ok(event) = serde_json::from_str::<Value>(&row.payload) else {
                continue;
            };
            match &mut read {
                None => read = tool_images::read_call(&event, call, path),
                Some(read) if tool_images::is_result(&event, call) => {
                    read.landed = Some(row.created_at);
                    break;
                }
                Some(_) => {}
            }
        }
        let landed = read.as_ref().is_some_and(|read| read.landed.is_some());
        match page.last() {
            Some(last) if page.len() == LOG_PAGE && !landed => after = last.seq,
            _ => return Ok(read),
        }
    }
}

pub fn changed_since(meta: &std::fs::Metadata, read_at: Option<f64>) -> bool {
    let modified = (meta.modified().ok())
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|at| at.as_secs_f64() * 1000.);
    (read_at.zip(modified)).is_some_and(|(read, modified)| modified > read)
}

async fn file_as_read(wanted: &Wanted) -> Option<SessionImageLookup> {
    let path = resolve(&wanted.cwd, &wanted.read.path);
    let landed = wanted.read.landed;
    let opened = blocking(move || {
        Ok(match open_image(&path, None) {
            Opened::File(file, len) if !changed_since(&file.metadata()?, landed) => {
                Some((file, len))
            }
            _ => None,
        })
    });
    let (file, len) = opened.await.ok()??;
    (from_file(file, len, None).await.ok())
        .filter(|lookup| matches!(lookup, SessionImageLookup::Found { .. }))
}

async fn from_file(file: File, len: u64, fit: Option<ImageFit>) -> Result<SessionImageLookup> {
    let Some(hold) = SCALES.hold(len).await else {
        return Ok(SessionImageLookup::TooLarge { bytes: len });
    };
    let (source, bytes) = Source::File(file, len).read().await?;
    fitted(source, bytes, hold, fit).await
}

async fn kept_of(wanted: Wanted) -> Result<Option<Kept>> {
    let deadline = Instant::now() + wanted.line_due_within(crate::store::now_ms());
    let wanted = std::sync::Arc::new(wanted);
    loop {
        let last = Instant::now() >= deadline;
        let looked = wanted.clone();
        let kept = blocking(move || Ok(tool_images::find(&looked))).await?;
        if kept.is_some() || last {
            return Ok(kept);
        }
        tokio::time::sleep(LATE_POLL).await;
    }
}

async fn fitted(
    source: Source,
    bytes: Vec<u8>,
    hold: ImageHold,
    fit: Option<ImageFit>,
) -> Result<SessionImageLookup> {
    let Some(format) = ImageFormat::sniff(&bytes) else {
        return Ok(SessionImageLookup::Unsupported);
    };
    match fit {
        Some(fit) => sized(format, source, bytes, hold, fit).await,
        None => Ok(original(format, bytes, hold)),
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
    source: Source,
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
            let (_, bytes) = source.read().await?;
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
