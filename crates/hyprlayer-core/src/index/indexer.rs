use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use xxhash_rust::xxh3::xxh3_64;

use super::roots::ThoughtsRoot;
use super::search;
use crate::agent::Harness;
use crate::docs::excerpt::excerpt;
use crate::docs::frontmatter::{self, Frontmatter};

const BODY_SEARCH_CAP: usize = 256 * 1024;
const FRONTMATTER_READ_CAP: usize = 64 * 1024;
const MAX_SCAN_DEPTH: usize = 12;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    rename_all = "camelCase",
    tag = "kind",
    rename_all_fields = "camelCase"
)]
pub enum Area {
    User { name: String },
    Shared,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocMeta {
    pub id: String,
    pub rel_path: String,
    pub project: Option<String>,
    pub area: Area,
    pub scope: String,
    pub profile: Option<String>,
    pub backend: String,
    pub fm: Frontmatter,
    pub fm_warnings: Vec<String>,
    pub mtime_ms: f64,
    pub size_bytes: f64,
    // New response fields stay tolerant while `PROTOCOL_VERSION` is pinned.
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub agent: Option<DocAgent>,
}

/// The newest harness session that wrote a doc.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocAgent {
    pub harness: Harness,
    pub session_id: String,
    pub workstream_id: String,
    /// `None` once the workstream is archived or gone.
    pub project_path: Option<String>,
    pub at_ms: f64,
}

impl DocMeta {
    pub(crate) fn project_key(&self) -> Option<&str> {
        self.project.as_deref().or(self.fm.project.as_deref())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagMode {
    And,
    #[default]
    Or,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    Relevance,
    #[default]
    Date,
    Mtime,
    Title,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThoughtQuery {
    pub text: Option<String>,
    pub types: Vec<String>,
    pub statuses: Vec<String>,
    pub projects: Vec<String>,
    pub scopes: Vec<String>,
    pub authors: Vec<String>,
    pub tags: Vec<String>,
    pub tag_mode: TagMode,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub sort: SortKey,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub unread_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryResult {
    pub total: u32,
    pub items: Vec<DocMeta>,
    /// Distinct projects across the whole matched set, not just this page.
    #[serde(default)]
    pub projects: u32,
    /// Unread docs across the whole matched set.
    #[serde(default)]
    pub unread: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStats {
    pub indexed: u32,
    pub skipped: u32,
    pub errors: u32,
}

#[derive(Debug)]
pub(super) struct DocRecord {
    pub(super) meta: DocMeta,
    pub(super) content_hash: u64,
}

#[derive(Debug, Default)]
struct ScanJournal {
    touched: HashSet<String>,
    gone: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct ThoughtsIndex {
    pub(super) records: RwLock<HashMap<String, Arc<DocRecord>>>,
    journal: Mutex<Option<ScanJournal>>,
    scan_lock: Mutex<()>,
}

impl ThoughtsIndex {
    pub fn new() -> Self {
        Self::default()
    }

    fn journal(&self) -> MutexGuard<'_, Option<ScanJournal>> {
        self.journal.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, f: impl FnOnce(&mut ScanJournal)) {
        if let Some(journal) = self.journal().as_mut() {
            f(journal);
        }
    }

    pub fn full_scan(&self, roots: &[ThoughtsRoot]) -> ScanStats {
        let _serial = self
            .scan_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *self.journal() = Some(ScanJournal::default());

        let mut stats = ScanStats::default();
        let mut fresh: HashMap<String, Arc<DocRecord>> = HashMap::new();

        for root in roots {
            if !root.root.is_dir() {
                tracing::warn!(root = %root.root.display(), "thoughts root missing, skipping scan");
                continue;
            }
            let walker = WalkDir::new(&root.root)
                .follow_links(true)
                .max_depth(MAX_SCAN_DEPTH)
                .into_iter()
                .filter_entry(|e| {
                    e.depth() == 0 || !is_ignored_component(&e.file_name().to_string_lossy())
                });
            for entry in walker {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        tracing::warn!(error = %err, "scan error");
                        stats.errors += 1;
                        continue;
                    }
                };
                if !entry.file_type().is_file() {
                    continue;
                }
                let abs = entry.path();
                let Some(parts) = Self::classify(root, abs) else {
                    stats.skipped += 1;
                    continue;
                };
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(err) => {
                        tracing::warn!(error = %err, path = %abs.display(), "stat error");
                        stats.errors += 1;
                        continue;
                    }
                };
                let Some(prefix) = read_capped_prefix(abs, FRONTMATTER_READ_CAP) else {
                    stats.errors += 1;
                    continue;
                };
                let record = build_record(root, abs, parts, &meta, prefix);
                fresh.insert(record.meta.id.clone(), Arc::new(record));
                stats.indexed += 1;
            }
        }

        let mut map = self.records.write().expect("index lock poisoned");
        let journal = self.journal().take().unwrap_or_default();
        let under_roots = |id: &str| roots.iter().any(|r| Path::new(id).starts_with(&r.root));
        map.retain(|id, _| journal.touched.contains(id) && under_roots(id));
        map.extend(fresh.into_iter().filter(|(id, _)| {
            !journal.touched.contains(id)
                && !journal.gone.iter().any(|g| Path::new(id).starts_with(g))
        }));
        stats
    }

    pub fn upsert_path(&self, root: &ThoughtsRoot, abs: &Path) -> Option<String> {
        let parts = Self::classify(root, abs)?;
        let id = abs.to_string_lossy().into_owned();
        let meta = std::fs::metadata(abs).ok()?;
        let prefix = read_capped_prefix(abs, FRONTMATTER_READ_CAP)?;
        let size_bytes = meta.len() as f64;
        let mtime_ms = mtime_ms_from(&meta);
        let hash = xxh3_64(&prefix);

        let stored = {
            let map = self.records.read().expect("index lock poisoned");
            self.note(|j| {
                j.touched.insert(id.clone());
            });
            map.get(&id).map(|r| {
                let unchanged = r.content_hash == hash && r.meta.size_bytes == size_bytes;
                (unchanged, r.meta.mtime_ms)
            })
        };
        match stored {
            Some((true, stored_mtime)) if stored_mtime == mtime_ms => return None,
            Some((true, _)) => {
                let record = build_record(root, abs, parts, &meta, prefix);
                self.records
                    .write()
                    .expect("index lock poisoned")
                    .insert(id, Arc::new(record));
                return None;
            }
            _ => {}
        }

        let record = build_record(root, abs, parts, &meta, prefix);
        self.records
            .write()
            .expect("index lock poisoned")
            .insert(id.clone(), Arc::new(record));
        Some(id)
    }

    /// Indexes the docs already inside a directory that just appeared, which a watch added after
    /// them never reports.
    pub fn upsert_subtree(&self, root: &ThoughtsRoot, dir: &Path) -> Vec<String> {
        WalkDir::new(dir)
            .follow_links(true)
            .max_depth(MAX_SCAN_DEPTH)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !is_ignored_component(&e.file_name().to_string_lossy())
            })
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| self.upsert_path(root, e.path()))
            .collect()
    }

    pub fn remove_path(&self, abs: &Path) -> Option<String> {
        let id = abs.to_string_lossy().into_owned();
        let mut map = self.records.write().expect("index lock poisoned");
        self.note(|j| {
            j.touched.insert(id.clone());
        });
        map.remove(&id).map(|_| id)
    }

    pub(crate) fn remove_missing(&self) -> Vec<String> {
        let ids: Vec<String> = {
            let map = self.records.read().expect("index lock poisoned");
            map.keys().cloned().collect()
        };
        let missing: Vec<String> = ids
            .into_iter()
            .filter(|id| !Path::new(id).exists())
            .collect();
        if missing.is_empty() {
            return missing;
        }
        let mut map = self.records.write().expect("index lock poisoned");
        self.note(|j| j.touched.extend(missing.iter().cloned()));
        missing
            .into_iter()
            .filter(|id| map.remove(id).is_some())
            .collect()
    }

    pub(crate) fn remove_subtree(&self, prefix: &Path) -> Vec<String> {
        let mut map = self.records.write().expect("index lock poisoned");
        self.note(|j| j.gone.push(prefix.to_path_buf()));
        let ids: Vec<String> = map
            .keys()
            .filter(|id| Path::new(id.as_str()).starts_with(prefix))
            .cloned()
            .collect();
        for id in &ids {
            map.remove(id);
        }
        ids
    }

    pub fn query(&self, q: &ThoughtQuery) -> QueryResult {
        self.query_with(q, |_, _| false)
    }

    /// `is_unread` gets each record's content hash; it runs under the read
    /// lock, before any body is read.
    pub fn query_with(
        &self,
        q: &ThoughtQuery,
        is_unread: impl Fn(&DocMeta, u64) -> bool,
    ) -> QueryResult {
        let matcher = search::TextMatcher::new(search::parse_needles(q.text.as_deref()));
        let has_text = matcher.is_some();

        let candidates: Vec<(Arc<DocRecord>, bool)> = {
            let map = self.records.read().expect("index lock poisoned");
            map.values()
                .filter(|r| search::passes_filters(q, &r.meta))
                .map(|r| (Arc::clone(r), is_unread(&r.meta, r.content_hash)))
                .filter(|(_, unread)| *unread || !q.unread_only)
                .collect()
        };

        let mut matched: Vec<(Arc<DocRecord>, bool, u32)> = Vec::with_capacity(candidates.len());
        for (record, unread) in candidates {
            let score = match &matcher {
                Some(m) => {
                    let Some(body) = read_body_for_search(Path::new(&record.meta.id)) else {
                        continue;
                    };
                    match search::text_score(m, &record.meta, &body) {
                        Some(score) => score,
                        None => continue,
                    }
                }
                None => 0,
            };
            matched.push((record, unread, score));
        }

        matched.sort_by(|a, b| {
            search::compare_docs(q.sort, has_text, (&a.0.meta, a.2), (&b.0.meta, b.2))
        });

        let total = matched.len() as u32;
        let projects = matched
            .iter()
            .filter_map(|(record, _, _)| record.meta.project_key())
            .collect::<HashSet<_>>()
            .len() as u32;
        let unread = matched.iter().filter(|(_, unread, _)| *unread).count() as u32;
        let offset = q.offset.unwrap_or(0) as usize;
        let limit = q.limit.map_or(usize::MAX, |l| l as usize);
        let items = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(record, unread, _)| DocMeta {
                unread,
                ..record.meta.clone()
            })
            .collect();
        QueryResult {
            total,
            items,
            projects,
            unread,
        }
    }

    pub fn get(&self, id: &str) -> Option<DocMeta> {
        self.records
            .read()
            .expect("index lock poisoned")
            .get(id)
            .map(|r| r.meta.clone())
    }

    pub(crate) fn content_hash(&self, id: &str) -> Option<u64> {
        self.records
            .read()
            .expect("index lock poisoned")
            .get(id)
            .map(|r| r.content_hash)
    }

    /// The project's docs whose frontmatter names `branch`, as the plan and research skills write it,
    /// dated `since` (`YYYY-MM-DD`) or later; an undated doc counts.
    pub fn on_branch(&self, project: &str, branch: &str, since: &str) -> Vec<String> {
        let map = self.records.read().expect("index lock poisoned");
        let mut ids: Vec<String> = map
            .values()
            .filter(|r| r.meta.project.as_deref() == Some(project))
            .filter(|r| r.meta.fm.extra.get("branch").map(String::as_str) == Some(branch))
            .filter(|r| r.meta.fm.date.as_deref().is_none_or(|d| d >= since))
            .map(|r| r.meta.id.clone())
            .collect();
        ids.sort();
        ids
    }

    pub fn doc_path(&self, id: &str) -> Option<PathBuf> {
        self.records
            .read()
            .expect("index lock poisoned")
            .get(id)
            .map(|r| PathBuf::from(&r.meta.id))
    }

    pub fn resolve_id(&self, id: &str) -> Option<String> {
        {
            let map = self.records.read().expect("index lock poisoned");
            if map.contains_key(id) {
                return Some(id.to_string());
            }
        }
        let canonical = dunce::canonicalize(id).ok()?;
        let canonical = canonical.to_string_lossy().into_owned();
        let map = self.records.read().expect("index lock poisoned");
        map.contains_key(&canonical).then_some(canonical)
    }

    pub fn classify(
        root: &ThoughtsRoot,
        abs: &Path,
    ) -> Option<(String, Option<String>, Area, String)> {
        let rel = abs.strip_prefix(&root.root).ok()?;
        let mut comps: Vec<&str> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(os) => comps.push(os.to_str()?),
                _ => return None,
            }
        }
        if comps.is_empty() {
            return None;
        }
        if !abs
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            return None;
        }
        if comps.iter().any(|c| is_ignored_component(c)) {
            return None;
        }
        let rel_path = comps.join("/");

        if comps.len() >= 4 && comps[0] == root.repos_dir {
            let project = Some(comps[1].to_string());
            let (area, scope) = area_for(comps[2]);
            return Some((rel_path, project, area, scope.to_string()));
        }
        if comps.len() >= 3 && comps[0] == root.global_dir {
            let (area, _) = area_for(comps[1]);
            return Some((rel_path, None, area, "global".to_string()));
        }
        Some((rel_path, None, Area::Other, "shared".to_string()))
    }
}

fn is_ignored_component(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "searchable" | "_comments" | "node_modules")
}

fn area_for(seg: &str) -> (Area, &'static str) {
    if seg == "shared" {
        (Area::Shared, "shared")
    } else {
        (
            Area::User {
                name: seg.to_string(),
            },
            "user",
        )
    }
}

fn read_capped_prefix(abs: &Path, cap: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(abs)
        .ok()?
        .take(cap as u64)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

fn read_body_for_search(abs: &Path) -> Option<Vec<u8>> {
    let mut buf = read_capped_prefix(abs, FRONTMATTER_READ_CAP + BODY_SEARCH_CAP)?;
    let offset = frontmatter::body_offset_bytes(&buf);
    if offset >= buf.len() {
        return Some(Vec::new());
    }
    buf.drain(..offset);
    buf.truncate(truncate_bytes_at_char_boundary(&buf, BODY_SEARCH_CAP));
    Some(buf)
}

pub(crate) fn mtime_ms_from(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_millis() as f64)
}

fn build_record(
    root: &ThoughtsRoot,
    abs: &Path,
    (rel_path, project, area, path_scope): (String, Option<String>, Area, String),
    meta: &std::fs::Metadata,
    prefix: Vec<u8>,
) -> DocRecord {
    let size_bytes = meta.len() as f64;
    let content_hash = xxh3_64(&prefix);
    let content = String::from_utf8_lossy(&prefix);
    let parsed = frontmatter::parse(&content);
    let excerpt = excerpt(content.get(parsed.body_offset..).unwrap_or(""));
    let mut fm = parsed.fm;
    frontmatter::apply_path_fallbacks(&mut fm, abs);

    let scope = if area == Area::Other {
        fm.scope
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or(path_scope)
    } else {
        path_scope
    };

    DocRecord {
        meta: DocMeta {
            id: abs.to_string_lossy().into_owned(),
            rel_path,
            project,
            area,
            scope,
            profile: root.profile.clone(),
            backend: root.backend.as_str().to_string(),
            fm,
            fm_warnings: parsed.warnings,
            mtime_ms: mtime_ms_from(meta),
            size_bytes,
            excerpt,
            unread: false,
            agent: None,
        },
        content_hash,
    }
}

pub fn unindexed_meta(abs: &Path, content: &str) -> DocMeta {
    let parsed = frontmatter::parse(content);
    let excerpt = excerpt(content.get(parsed.body_offset..).unwrap_or(""));
    let mut fm = parsed.fm;
    frontmatter::apply_path_fallbacks(&mut fm, abs);

    let scope = fm
        .scope
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "shared".to_string());

    let rel_path = abs
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();

    let mtime_ms = std::fs::metadata(abs)
        .map(|m| mtime_ms_from(&m))
        .unwrap_or(0.0);

    DocMeta {
        id: abs.to_string_lossy().into_owned(),
        rel_path,
        project: None,
        area: Area::Other,
        scope,
        profile: None,
        backend: String::new(),
        fm,
        fm_warnings: parsed.warnings,
        mtime_ms,
        size_bytes: content.len() as f64,
        excerpt,
        unread: false,
        agent: None,
    }
}

fn truncate_bytes_at_char_boundary(bytes: &[u8], max: usize) -> usize {
    if bytes.len() <= max {
        return bytes.len();
    }
    let mut end = max;
    while end > 0 && (bytes[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    end
}
