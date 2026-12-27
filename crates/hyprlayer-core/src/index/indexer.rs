use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use xxhash_rust::xxh3::Xxh3;

use super::roots::ThoughtsRoot;
use super::search;
use super::spelling::{self, Listings, Spellings};
use crate::agent::Harness;
use crate::docs::excerpt::excerpt;
use crate::docs::frontmatter::{self, Frontmatter};

const BODY_SEARCH_CAP: usize = 256 * 1024;
const FRONTMATTER_READ_CAP: usize = 64 * 1024;
const MAX_SCAN_DEPTH: usize = 12;
const UNLOCKED_REREADS: usize = 3;
const REMOVED_TTL: Duration = Duration::from_secs(60);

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
    pub(super) added_seq: u64,
}

type Records = HashMap<String, Arc<DocRecord>>;

#[derive(Debug, Default)]
pub struct ThoughtsIndex {
    pub(super) records: RwLock<Records>,
    removed: RwLock<HashMap<String, (u64, f64, u64, Instant)>>,
    seq: AtomicU64,
    roots: RwLock<Vec<PathBuf>>,
    changed_mid_scan: Mutex<Option<HashSet<PathBuf>>>,
    scan_lock: Mutex<()>,
    listings: Listings,
}

struct Scan<'a> {
    roots: &'a [ThoughtsRoot],
    listings: &'a Listings,
    records: Records,
    unreadable: HashSet<String>,
    stats: ScanStats,
}

impl Scan<'_> {
    fn walk(&mut self, root: &ThoughtsRoot, dir: &Path) {
        for entry in doc_walk(dir) {
            match entry {
                Ok((path, true)) => self.read(root, &path),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "scan error");
                    self.stats.errors += 1;
                }
            }
        }
    }

    fn read(&mut self, root: &ThoughtsRoot, abs: &Path) {
        let Some(parts) = ThoughtsIndex::classify(root, abs) else {
            self.stats.skipped += 1;
            return;
        };
        let id = abs.to_string_lossy().into_owned();
        match read_doc(abs) {
            Some((meta, prefix, hash)) => {
                let record = build_record(root, abs, parts, &meta, prefix, hash, 0);
                self.records.insert(id, Arc::new(record));
            }
            None => {
                tracing::warn!(path = %abs.display(), "doc not readable, skipping it");
                self.stats.errors += 1;
                self.unreadable.insert(id);
            }
        }
    }

    fn reread(&mut self, changed: &HashSet<PathBuf>) {
        let mut spellings = Spellings::new(self.listings);
        let mut cleared: HashSet<PathBuf> = HashSet::new();
        let mut found: Vec<(&ThoughtsRoot, PathBuf, bool)> = Vec::new();
        let roots = self.roots;
        for root in roots {
            for path in changed.iter().filter(|path| path.starts_with(&root.root)) {
                let on_disk = spellings.on_disk(&root.root, path).and_then(|real| {
                    std::fs::metadata(spelling::lookup_form(&real))
                        .ok()
                        .filter(|meta| meta.is_file() || meta.is_dir())
                        .map(|meta| (real, meta.is_dir()))
                });
                match &on_disk {
                    Some((real, false)) if real == path => {}
                    Some((real, true)) => {
                        cleared.extend([path.clone(), real.clone()]);
                    }
                    _ => {
                        cleared.insert(path.clone());
                    }
                }
                found.extend(on_disk.map(|(real, is_dir)| (root, real, is_dir)));
            }
        }
        if !cleared.is_empty() {
            self.records
                .retain(|id, _| !Path::new(id).ancestors().any(|a| cleared.contains(a)));
        }
        for (root, path, is_dir) in found {
            if is_dir {
                self.walk(root, &path);
            } else {
                self.read(root, &path);
            }
        }
    }
}

impl ThoughtsIndex {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn changed_mid_scan(&self) -> MutexGuard<'_, Option<HashSet<PathBuf>>> {
        self.changed_mid_scan
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn note_changed<'a>(&self, paths: impl IntoIterator<Item = &'a Path>) {
        if let Some(changed) = self.changed_mid_scan().as_mut() {
            changed.extend(paths.into_iter().map(Path::to_path_buf));
        }
    }

    pub fn full_scan(&self, roots: &[ThoughtsRoot]) -> ScanStats {
        let _serial = self
            .scan_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *self.changed_mid_scan() = Some(HashSet::new());
        self.listings.forget();
        *self.roots.write().expect("index lock poisoned") =
            roots.iter().map(|root| root.root.clone()).collect();

        let mut scan = Scan {
            roots,
            listings: &self.listings,
            records: Records::new(),
            unreadable: HashSet::new(),
            stats: ScanStats::default(),
        };
        for root in roots {
            if root.root.is_dir() {
                scan.walk(root, &root.root);
            } else {
                tracing::warn!(root = %root.root.display(), "thoughts root missing, skipping scan");
            }
        }

        // WHY: a change can land on either side of the walk's read, so only the disk says which is newer.
        for _ in 0..UNLOCKED_REREADS {
            let changed = self.changed_mid_scan().replace(HashSet::new());
            match changed.filter(|changed| !changed.is_empty()) {
                Some(changed) => scan.reread(&changed),
                None => break,
            }
        }
        let mut map = self.records.write().expect("index lock poisoned");
        let changed = self.changed_mid_scan().take().unwrap_or_default();
        scan.reread(&changed);

        // WHY: a virus scanner can hold a doc for a moment, and no event follows when it lets go.
        for id in scan.unreadable {
            if let Some(known) = map.remove(&id).filter(|_| Path::new(&id).is_file()) {
                scan.records.entry(id).or_insert(known);
            }
        }
        let gone: Vec<(String, Arc<DocRecord>)> = map
            .iter()
            .filter(|(id, _)| !scan.records.contains_key(*id))
            .map(|(id, rec)| (id.clone(), Arc::clone(rec)))
            .collect();
        let removed_seq = (!gone.is_empty()).then(|| self.next_seq());
        let added_seq = self.next_seq();
        for (id, rec) in &mut scan.records {
            let seq = map.get(id).map(|prev| prev.added_seq).unwrap_or(added_seq);
            if let Some(inner) = Arc::get_mut(rec)
                && inner.added_seq == 0
            {
                inner.added_seq = seq;
            }
        }
        *map = scan.records;
        let indexed = map.len() as u32;
        drop(map);
        if let Some(removed_seq) = removed_seq {
            self.note_removed_at(gone, removed_seq);
        }
        // WHY: the debouncer drops both events of a doc created and deleted within one window.
        self.remove_missing(
            &roots
                .iter()
                .map(|root| root.root.as_path())
                .collect::<Vec<_>>(),
        );
        ScanStats {
            indexed,
            ..scan.stats
        }
    }

    pub fn upsert_path(&self, root: &ThoughtsRoot, abs: &Path) -> Option<String> {
        Self::classify(root, abs)?;
        self.note_changed([abs]);
        let spelled = self.spellings().on_disk(&root.root, abs)?;
        self.upsert_spelled(root, &spelled)
    }

    pub(super) fn upsert_spelled(&self, root: &ThoughtsRoot, abs: &Path) -> Option<String> {
        let parts = Self::classify(root, abs)?;
        self.note_changed([abs]);
        let id = abs.to_string_lossy().into_owned();
        let (meta, prefix, hash) = read_doc(abs)?;
        let size_bytes = meta.len() as f64;
        let mtime_ms = mtime_ms_from(&meta);

        let stored = {
            let map = self.records.read().expect("index lock poisoned");
            map.get(&id).map(|r| {
                let unchanged = r.content_hash == hash && r.meta.size_bytes == size_bytes;
                (unchanged, r.meta.mtime_ms, r.added_seq)
            })
        };
        match stored {
            Some((true, stored_mtime, _)) if stored_mtime == mtime_ms => return None,
            Some((true, _, added_seq)) => {
                let record = build_record(root, abs, parts, &meta, prefix, hash, added_seq);
                self.records
                    .write()
                    .expect("index lock poisoned")
                    .insert(id, Arc::new(record));
                return None;
            }
            _ => {}
        }

        let added_seq = stored.map_or_else(|| self.next_seq(), |(_, _, seq)| seq);
        let record = build_record(root, abs, parts, &meta, prefix, hash, added_seq);
        self.records
            .write()
            .expect("index lock poisoned")
            .insert(id.clone(), Arc::new(record));
        self.removed
            .write()
            .expect("index lock poisoned")
            .remove(&id);
        Some(id)
    }

    /// Indexes the docs already inside a directory that just appeared, which a watch added after
    /// them never reports.
    pub fn upsert_subtree(&self, root: &ThoughtsRoot, dir: &Path) -> Vec<String> {
        doc_walk(dir)
            .filter_map(Result::ok)
            .filter(|(_, is_file)| *is_file)
            .filter_map(|(path, _)| self.upsert_spelled(root, &path))
            .collect()
    }

    fn note_removed(&self, entries: impl IntoIterator<Item = (String, Arc<DocRecord>)>) {
        let entries: Vec<_> = entries.into_iter().collect();
        if entries.is_empty() {
            return;
        }
        let seq = self.next_seq();
        self.note_removed_at(entries, seq);
    }

    fn note_removed_at(
        &self,
        entries: impl IntoIterator<Item = (String, Arc<DocRecord>)>,
        seq: u64,
    ) {
        let now = Instant::now();
        let mut removed = self.removed.write().expect("index lock poisoned");
        removed.retain(|_, (_, _, _, at)| now.duration_since(*at) < REMOVED_TTL);
        for (id, rec) in entries {
            removed.insert(id, (rec.content_hash, rec.meta.size_bytes, seq, now));
        }
    }

    pub fn remove_path(&self, abs: &Path) -> Option<String> {
        self.note_changed([abs]);
        let id = abs.to_string_lossy().into_owned();
        let rec = self
            .records
            .write()
            .expect("index lock poisoned")
            .remove(&id)?;
        self.note_removed([(id.clone(), rec)]);
        Some(id)
    }

    pub(crate) fn remove_missing(&self, roots: &[&Path]) -> Vec<String> {
        let ids = self
            .records
            .read()
            .expect("index lock poisoned")
            .keys()
            .cloned()
            .collect();
        self.remove_stale(roots, ids)
    }

    pub(crate) fn remove_respelled(&self, roots: &[&Path], gone: &HashSet<PathBuf>) -> Vec<String> {
        let folded: HashSet<PathBuf> = gone.iter().map(|path| fold(path)).collect();
        let ids: Vec<String> = self
            .records
            .read()
            .expect("index lock poisoned")
            .keys()
            .cloned()
            .collect();
        let named = ids
            .into_iter()
            .filter(|id| fold(Path::new(id)).ancestors().any(|a| folded.contains(a)))
            .collect();
        self.remove_stale(roots, named)
    }

    fn remove_stale(&self, roots: &[&Path], ids: Vec<String>) -> Vec<String> {
        let mut sweep = Spellings::sweeping(&self.listings);
        let missing: Vec<String> = ids
            .into_iter()
            .filter(|id| !sweep.is_current(roots, Path::new(id)))
            .collect();
        if missing.is_empty() {
            return missing;
        }
        self.note_changed(missing.iter().map(Path::new));
        let mut map = self.records.write().expect("index lock poisoned");
        let taken: Vec<(String, Arc<DocRecord>)> = missing
            .into_iter()
            .filter_map(|id| map.remove(&id).map(|rec| (id, rec)))
            .collect();
        drop(map);
        let ids = taken.iter().map(|(id, _)| id.clone()).collect();
        self.note_removed(taken);
        ids
    }

    pub(crate) fn remove_subtree(&self, prefix: &Path) -> Vec<String> {
        self.note_changed([prefix]);
        let mut map = self.records.write().expect("index lock poisoned");
        let ids: Vec<String> = map
            .keys()
            .filter(|id| Path::new(id.as_str()).starts_with(prefix))
            .cloned()
            .collect();
        let taken: Vec<(String, Arc<DocRecord>)> = ids
            .iter()
            .filter_map(|id| map.remove(id).map(|rec| (id.clone(), rec)))
            .collect();
        drop(map);
        self.note_removed(taken);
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

    pub fn respelled(&self, stored: Vec<String>) -> Vec<(String, String)> {
        let map = self.records.read().expect("index lock poisoned");
        super::respell::moves(stored, map.keys().map(String::as_str))
    }

    pub fn resolve_id(&self, id: &str) -> Option<String> {
        let indexed = |path: &Path| {
            let id = path.to_string_lossy();
            let map = self.records.read().expect("index lock poisoned");
            map.contains_key(id.as_ref()).then(|| id.into_owned())
        };
        let path = Path::new(id);
        indexed(path)
            .or_else(|| self.spelled(path).and_then(|spelled| indexed(&spelled)))
            .or_else(|| dunce::canonicalize(path).ok().and_then(|c| indexed(&c)))
    }

    pub fn resolve_for_read(&self, id: &str) -> Option<String> {
        self.resolve_id(id).or_else(|| self.moved_to(id))
    }

    fn moved_to(&self, id: &str) -> Option<String> {
        let (hash, size, removed_seq) = {
            let removed = self.removed.read().expect("index lock poisoned");
            let &(hash, size, seq, at) = removed.get(id)?;
            (size > 0.0 && at.elapsed() < REMOVED_TTL).then_some((hash, size, seq))?
        };
        let map = self.records.read().expect("index lock poisoned");
        let mut matches = map
            .values()
            .filter(|r| {
                r.added_seq > removed_seq && r.content_hash == hash && r.meta.size_bytes == size
            })
            .map(|r| r.meta.id.as_str());
        let only = matches.next()?;
        matches.next().is_none().then(|| only.to_string())
    }

    fn spelled(&self, path: &Path) -> Option<PathBuf> {
        let root = self
            .roots
            .read()
            .expect("index lock poisoned")
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())?
            .clone();
        self.spellings().on_disk(&root, path)
    }

    pub(super) fn spellings(&self) -> Spellings<'_> {
        Spellings::new(&self.listings)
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

pub(super) fn is_ignored_component(name: &str) -> bool {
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

fn doc_walk(dir: &Path) -> impl Iterator<Item = walkdir::Result<(PathBuf, bool)>> + '_ {
    let walked = spelling::walk_form(dir).into_owned();
    let read_verbatim = dir.to_str().is_some_and(spelling::is_verbatim);
    WalkDir::new(&walked)
        .follow_links(true)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            // WHY: ids keep the root's form, and a doc under a folder a plain path cannot open would read another.
            e.depth() == 0
                || !(is_ignored_component(&name) || !read_verbatim && !spelling::plain_opens(&name))
        })
        .map(move |entry| {
            entry.map(|entry| {
                let path = match entry.path().strip_prefix(&walked) {
                    Ok(rel) if !rel.as_os_str().is_empty() => dir.join(rel),
                    _ => dir.to_path_buf(),
                };
                (path, entry.file_type().is_file())
            })
        })
}

fn read_doc(abs: &Path) -> Option<(std::fs::Metadata, Vec<u8>, u64)> {
    let meta = std::fs::metadata(abs).ok()?;
    let (prefix, hash) = read_prefix_and_hash(abs, FRONTMATTER_READ_CAP)?;
    Some((meta, prefix, hash))
}

fn read_prefix_and_hash(abs: &Path, cap: usize) -> Option<(Vec<u8>, u64)> {
    use std::io::Read;
    let mut file = std::fs::File::open(abs).ok()?;
    let mut hasher = Xxh3::new();
    let mut prefix = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
        if prefix.len() < cap {
            let take = (cap - prefix.len()).min(n);
            prefix.extend_from_slice(&chunk[..take]);
        }
    }
    Some((prefix, hasher.digest()))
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
    content_hash: u64,
    added_seq: u64,
) -> DocRecord {
    let size_bytes = meta.len() as f64;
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
        added_seq,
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

fn fold(path: &Path) -> PathBuf {
    PathBuf::from(spelling::fold(path.as_os_str()))
}
