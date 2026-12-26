use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use memchr::{memchr, memmem};
use serde_json::Value;

use super::image_paths::is_image_path;

const CHUNK: usize = 256 << 10;
const HEAD: usize = 64 << 10;
const MAX_INDEXED_FILES: usize = 512;

static INDEXES: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(Mutex::default);

struct Cached {
    used: u64,
    index: Arc<Mutex<Index>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Log {
    Claude,
    Codex,
}

impl Log {
    fn image_marker(self) -> &'static [u8] {
        match self {
            Self::Claude => br#""type":"image""#,
            Self::Codex => br#""input_image""#,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Span {
    pub at: u64,
    pub len: u64,
    pub call: String,
    pub read: Option<String>,
}

struct Line<'a> {
    at: u64,
    len: u64,
    head: &'a [u8],
    images: usize,
}

impl Line<'_> {
    fn has(&self, needle: &[u8]) -> bool {
        memmem::find(self.head, needle).is_some()
    }

    fn whole(&self) -> Option<Value> {
        (self.len <= HEAD as u64)
            .then(|| serde_json::from_slice(self.head).ok())
            .flatten()
    }

    fn span(&self, call: &str, read: Option<String>) -> Span {
        Span {
            at: self.at,
            len: self.len,
            call: call.to_string(),
            read,
        }
    }
}

struct Script {
    call: String,
    only_one_view: bool,
    views: Vec<String>,
}

#[derive(Default)]
struct Index {
    file: Option<(u64, u64)>,
    scanned: u64,
    spans: HashMap<String, Vec<Span>>,
    running: Vec<Script>,
    reads: HashMap<String, String>,
}

pub(super) fn find(path: &Path, log: Log, call: &str) -> std::io::Result<Vec<Span>> {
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
        index.scanned = each_line(&mut file, from, log.image_marker(), |line| match log {
            Log::Claude => index.claude_line(&line),
            Log::Codex => index.codex_line(&line),
        })?;
    }
    Ok(index.spans.get(call).cloned().unwrap_or_default())
}

pub(super) fn forget(path: &Path) {
    INDEXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(path);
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

impl Index {
    fn note_read(&mut self, call: Option<&str>, path: Option<&str>) {
        if let (Some(call), Some(path)) = (call, path.filter(|path| is_image_path(path))) {
            self.reads.insert(call.to_string(), path.to_string());
        }
    }

    fn claude_line(&mut self, line: &Line) {
        if line.has(br#""type":"tool_use""#) && line.has(br#""name":"Read""#) {
            let row = line.whole().unwrap_or_default();
            for call in row["message"]["content"].as_array().into_iter().flatten() {
                self.note_read(call["id"].as_str(), call["input"]["file_path"].as_str());
            }
        }
        if line.images == 0 {
            return;
        }
        const KEY: &[u8] = br#""tool_use_id":""#;
        let ids: Vec<String> = memmem::find_iter(line.head, KEY)
            .filter_map(|at| quoted(&line.head[at + KEY.len()..]))
            .collect();
        for id in ids {
            if let Some(read) = self.reads.get(&id) {
                let span = line.span(&id, Some(read.clone()));
                self.spans.entry(id).or_default().push(span);
            }
        }
    }

    // WHY: codex's exec scripts name no view for an output image, so only a script that can hold one of each is matched.
    fn codex_line(&mut self, line: &Line) {
        if line.has(br#""type":"response_item","payload":{"type":"custom_tool_call_output""#) {
            let Some(call) = call_id(line.head) else {
                self.running.clear();
                return;
            };
            let Some(at) = self.running.iter().position(|s| s.call == call) else {
                return;
            };
            let script = self.running.remove(at);
            if let ([view], true, 1) = (&*script.views, script.only_one_view, line.images) {
                let span = line.span(&call, None);
                self.spans.entry(view.clone()).or_default().push(span);
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"function_call_output""#) {
            let call = call_id(line.head).filter(|_| line.images == 1);
            if let Some((call, read)) = call.and_then(|call| self.reads.remove_entry(&call)) {
                let span = line.span(&call, Some(read));
                self.spans.entry(call).or_default().push(span);
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"function_call""#) {
            let row = line.whole().unwrap_or_default();
            let arguments = row["payload"]["arguments"].as_str().unwrap_or_default();
            let arguments: Value = serde_json::from_str(arguments).unwrap_or_default();
            if row["payload"]["name"] == "view_image" {
                self.note_read(
                    row["payload"]["call_id"].as_str(),
                    arguments["path"].as_str(),
                );
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"custom_tool_call""#) {
            let Some(call) = call_id(line.head) else {
                return;
            };
            let only_one_view = line.whole().is_some_and(|row| {
                row["payload"]["name"] == "exec"
                    && row["payload"]["input"].as_str().is_some_and(views_once)
            });
            self.running.push(Script {
                call,
                only_one_view,
                views: Vec::new(),
            });
        } else if line.has(br#""item":{"type":"ImageView""#) {
            let view = line
                .whole()
                .filter(|row| row["payload"]["type"] == "item_completed")
                .and_then(|row| row["payload"]["item"]["id"].as_str().map(str::to_string));
            match (&mut *self.running, view) {
                ([script], Some(view)) => script.views.push(view),
                (running, _) => running.iter_mut().for_each(|s| s.only_one_view = false),
            }
        }
    }
}

fn views_once(script: &str) -> bool {
    let count = |needle: &str| script.matches(needle).count();
    count("tools") == 1 && count("tools.view_image(") == 1 && count("load(") == 0
}

fn call_id(head: &[u8]) -> Option<String> {
    const KEY: &[u8] = br#""call_id":""#;
    memmem::find(head, KEY).and_then(|at| quoted(&head[at + KEY.len()..]))
}

fn quoted(from: &[u8]) -> Option<String> {
    let end = memchr(b'"', from)?;
    std::str::from_utf8(&from[..end]).ok().map(str::to_string)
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
