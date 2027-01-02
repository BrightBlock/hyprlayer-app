use std::any::Any;
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hyprlayer_models::agent::Harness;
use memchr::{memchr, memmem};
use serde::Deserializer;
use serde::de::{DeserializeOwned, IgnoredAny, SeqAccess, Visitor};
use serde_json::Value;

use super::files::is_image_path;

const CHUNK: usize = 256 << 10;
const HEAD: usize = 64 << 10;
const MAX_INDEXED_FILES: usize = 512;

static INDEXES: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(Mutex::default);

pub struct ReadCall {
    pub path: String,
    pub nested: bool,
    pub landed: Option<f64>,
}

pub struct Wanted {
    pub call: String,
    pub read: ReadCall,
    pub harness: Harness,
    pub harness_sessions: Vec<String>,
    pub cwd: String,
    pub roots: Vec<PathBuf>,
}

impl Wanted {
    pub fn names(&self, recorded: &str) -> bool {
        Path::new(&self.cwd).join(recorded) == Path::new(&self.read.path)
            || recorded == self.read.path
    }
}

pub struct Place {
    cost: u64,
    read: Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
}

impl Place {
    pub fn new(cost: u64, read: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self {
            cost,
            read: Box::new(read),
        }
    }

    pub fn cost(&self) -> u64 {
        self.cost
    }

    pub fn read(&self) -> Option<Vec<u8>> {
        (self.read)()
    }
}

pub fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_call_id(call: &str) -> bool {
    !call.is_empty() && !call.contains(['"', '\\']) && !call.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub at: u64,
    pub len: u64,
    pub call: String,
    pub read: Option<String>,
}

pub struct Line<'a> {
    pub at: u64,
    pub len: u64,
    pub head: &'a [u8],
    pub images: usize,
}

impl Line<'_> {
    pub fn has(&self, needle: &[u8]) -> bool {
        memmem::find(self.head, needle).is_some()
    }

    pub fn whole(&self) -> Option<Value> {
        (self.len <= HEAD as u64)
            .then(|| serde_json::from_slice(self.head).ok())
            .flatten()
    }

    pub fn span(&self, call: &str, read: Option<String>) -> Span {
        Span {
            at: self.at,
            len: self.len,
            call: call.to_string(),
            read,
        }
    }
}

pub trait LogState: Default + Send + 'static {
    const IMAGE_MARKER: &'static [u8];
    fn on_line(&mut self, line: &Line<'_>, spans: &mut HashMap<String, Vec<Span>>);
}

struct Cached {
    used: u64,
    index: Arc<Mutex<Index>>,
}

#[derive(Default)]
struct Index {
    file: Option<(u64, u64)>,
    scanned: u64,
    spans: HashMap<String, Vec<Span>>,
    state: Option<Box<dyn Any + Send>>,
}

pub fn find_spans<S: LogState>(path: &Path, call: &str) -> std::io::Result<Vec<Span>> {
    let index = index_of(path);
    let mut index = index.lock().unwrap_or_else(PoisonError::into_inner);
    // WHY: opening a named pipe blocks until someone writes to it.
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let identity = identity(&meta);
    if index.file != Some(identity) || meta.len() < index.scanned {
        *index = Index {
            file: Some(identity),
            ..Index::default()
        };
    }
    if meta.len() > index.scanned {
        let from = index.scanned;
        let Index { spans, state, .. } = &mut *index;
        let entry = state.get_or_insert_with(|| Box::new(S::default()));
        if !entry.is::<S>() {
            *entry = Box::new(S::default());
        }
        let log_state = entry
            .downcast_mut::<S>()
            .expect("state initialized to S above");
        index.scanned = each_line(&mut file, from, S::IMAGE_MARKER, |line| {
            log_state.on_line(&line, spans);
        })?;
    }
    Ok(index.spans.get(call).cloned().unwrap_or_default())
}

pub fn forget(path: &Path) {
    INDEXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(path);
}

pub fn in_logs<S: LogState>(
    wanted: &Wanted,
    paths: Vec<PathBuf>,
    call: &str,
    extract: fn(&Path, &Span) -> Option<Vec<u8>>,
) -> Vec<Place> {
    paths
        .iter()
        .flat_map(|path| {
            find_spans::<S>(path, call)
                .inspect_err(|e| tracing::debug!("could not scan {}: {e}", path.display()))
                .unwrap_or_default()
                .into_iter()
                .filter(|span| span.read.as_deref().is_none_or(|read| wanted.names(read)))
                .map(|span| {
                    let path = path.clone();
                    let cost = span.len;
                    Place::new(cost, move || {
                        let image = extract(&path, &span);
                        if image.is_none() {
                            forget(&path);
                        }
                        image
                    })
                })
        })
        .collect()
}

pub fn note_read(reads: &mut HashMap<String, String>, call: Option<&str>, path: Option<&str>) {
    if let (Some(call), Some(path)) = (call, path.filter(|path| is_image_path(path))) {
        reads.insert(call.to_string(), path.to_string());
    }
}

pub fn quoted(from: &[u8]) -> Option<String> {
    let end = memchr(b'"', from)?;
    std::str::from_utf8(&from[..end]).ok().map(str::to_string)
}

pub fn parts<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    struct Parts<T>(PhantomData<T>);
    impl<'de, T: DeserializeOwned> Visitor<'de> for Parts<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("text or a list of parts")
        }

        fn visit_str<E>(self, _: &str) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }

        fn visit_unit<E>(self) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Vec<T>, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(Vec::new())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            std::iter::from_fn(|| seq.next_element().transpose()).collect()
        }
    }
    d.deserialize_any(Parts(PhantomData))
}

pub fn only<T>(items: impl IntoIterator<Item = T>) -> Option<T> {
    let mut items = items.into_iter();
    items.next().filter(|_| items.next().is_none())
}

pub fn data_uri(uri: &str) -> Option<Vec<u8>> {
    let (head, data) = uri.split_once(";base64,")?;
    head.starts_with("data:image/")
        .then(|| B64.decode(data).ok())
        .flatten()
}

pub fn read_line<T: DeserializeOwned>(path: &Path, span: &Span) -> Option<T> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(span.at)).ok()?;
    serde_json::from_reader(BufReader::new(file.take(span.len))).ok()
}

fn index_of(path: &Path) -> Arc<Mutex<Index>> {
    let mut all = INDEXES.lock().unwrap_or_else(PoisonError::into_inner);
    let used = all.values().map(|c| c.used).max().unwrap_or_default() + 1;
    if all.len() >= MAX_INDEXED_FILES && !all.contains_key(path) {
        let oldest = all
            .iter()
            .min_by_key(|(_, c)| c.used)
            .map(|(path, _)| path.clone());
        oldest.and_then(|path| all.remove(&path));
    }
    let cached = all.entry(path.to_path_buf()).or_insert_with(|| Cached {
        used,
        index: Arc::default(),
    });
    cached.used = used;
    cached.index.clone()
}

#[cfg(unix)]
fn identity(meta: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn identity(meta: &Metadata) -> (u64, u64) {
    let created = meta
        .created()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_nanos() as u64);
    (0, created)
}

fn each_line(
    file: &mut File,
    from: u64,
    marker: &[u8],
    mut each: impl FnMut(Line),
) -> std::io::Result<u64> {
    file.seek(SeekFrom::Start(from))?;
    let finder = memmem::Finder::new(marker);
    let mut chunk = vec![0; CHUNK];
    let mut head: Vec<u8> = Vec::with_capacity(HEAD);
    let mut seam: Vec<u8> = Vec::new();
    let (mut at, mut len, mut images) = (from, 0, 0);
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            return Ok(at);
        }
        let mut rest = &chunk[..read];
        while !rest.is_empty() {
            let end = memchr(b'\n', rest);
            let part = &rest[..end.unwrap_or(rest.len())];
            head.extend_from_slice(&part[..part.len().min(HEAD - head.len())]);
            images += finder.find_iter(part).count();
            let kept = marker.len() - 1;
            let joined = seam.len();
            seam.extend_from_slice(&part[..part.len().min(kept)]);
            images += finder
                .find_iter(&seam)
                .filter(|start| *start < joined && start + marker.len() > joined)
                .count();
            if part.len() > kept {
                seam.clear();
                seam.extend_from_slice(&part[part.len() - kept..]);
            } else {
                seam.drain(..seam.len().saturating_sub(kept));
            }
            len += part.len() as u64;
            let Some(end) = end else { break };
            each(Line {
                at,
                len,
                head: &head,
                images,
            });
            at += len + 1;
            (len, images) = (0, 0);
            head.clear();
            seam.clear();
            rest = &rest[end + 1..];
        }
    }
}
