use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hyprlayer_models::RuntimeEvent;
use hyprlayer_models::runtime::{DocStateChange, ThoughtsIndexUpdateKind};

use crate::config::{BackendConfig, EffectiveConfig};
use crate::docs::frontmatter::{FmPatch, patch_frontmatter};
use crate::docs::parts::{self, compose};
use crate::docs::templates::{DocTemplate, new_doc};
use crate::docs::vocab::DocType;
use crate::error::{CoreError, Result};
use crate::gitops::{self, ThoughtsRepoStatus};
use crate::index::related;
use crate::index::{
    DocCounts, DocMeta, QueryResult, ThoughtQuery, ThoughtsRoot, thoughts_roots, unindexed_meta,
};
use serde::{Deserialize, Serialize};

use super::HyprlayerRuntime;

pub use crate::docs::parts::FrontmatterEdit;
pub use crate::index::related::{RelatedLink, RelatedTarget};

fn ensure_running(runtime: &HyprlayerRuntime) -> Result<()> {
    if runtime.coordinator.is_stopped() {
        return Err(CoreError::RuntimeStopped);
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(join_err) => Err(CoreError::Io(std::io::Error::other(join_err.to_string()))),
    }
}

fn io_context(label: &str, err: std::io::Error) -> CoreError {
    CoreError::Io(std::io::Error::other(format!("{label}: {err}")))
}

static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

// WHY: named apart from the doc, whose own name may already be as long as the filesystem allows; and
// `*.tmp`, which the `.gitignore` we scaffold in a thoughts repo skips.
fn create_temp_beside(abs: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    loop {
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = abs.with_file_name(format!(".{:x}-{seq:x}.tmp", std::process::id()));
        match std::fs::File::create_new(&tmp) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            created => return created.map(|file| (tmp, file)),
        }
    }
}

fn replace_doc_file(abs: &Path, content: &str) -> Result<()> {
    let label = format!("write doc {}", abs.display());
    let existing = std::fs::metadata(abs).ok();
    // WHY: Windows refuses to rename over a read-only file, and a read-only temp file can't be rewritten later.
    if cfg!(windows)
        && existing
            .as_ref()
            .is_some_and(|m| m.permissions().readonly())
    {
        return Err(io_context(
            &label,
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the file is read-only; clear its read-only attribute to save",
            ),
        ));
    }
    let (tmp, mut file) = create_temp_beside(abs).map_err(|e| io_context(&label, e))?;
    let written = file.write_all(content.as_bytes());
    drop(file);
    let staged = written
        .and_then(|()| {
            // WHY: the rename replaces the inode, so the file would otherwise take the umask's mode.
            existing.map_or(Ok(()), |m| std::fs::set_permissions(&tmp, m.permissions()))
        })
        .and_then(|()| std::fs::rename(&tmp, abs));
    staged.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_context(&label, e)
    })
}

fn file_mtime_ms(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

// The tolerance absorbs the round trip through an f64 millisecond wire value;
// anything larger is a real external edit.
pub(super) fn ensure_not_stale(abs: &Path, base_mtime_ms: f64) -> Result<()> {
    if (file_mtime_ms(abs) - base_mtime_ms).abs() > 0.5 {
        return Err(CoreError::DocConflict);
    }
    Ok(())
}

fn document_from(meta: DocMeta, content: String, mtime_ms: f64) -> Document {
    let split = parts::split(&content);
    let body = split.body(&content).to_string();
    let frontmatter = split.block.map(str::to_string);
    let fm_error = split.fm_error;
    let fm_keys = split.keys;
    Document {
        meta,
        content,
        mtime_ms,
        body,
        frontmatter,
        fm_error,
        fm_keys,
    }
}

// `body`/`frontmatter`/`fm_error`/`fm_keys` are deliberately not
// `#[serde(default)]`: an app talking to an older server must fail to decode
// rather than get an empty `body` and later save it over the file.
// `MIN_SERVER_VERSION` keeps released servers (<= 0.8.4) out.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub meta: DocMeta,
    pub content: String,
    pub mtime_ms: f64,
    pub body: String,
    pub frontmatter: Option<String>,
    pub fm_error: Option<String>,
    pub fm_keys: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateDocumentRequest {
    pub project_repo_path: Option<String>,
    pub scope: String,
    pub doc_type: String,
    pub title: String,
    pub date: String,
    pub ticket: Option<String>,
    pub tags: Vec<String>,
}

pub struct LibraryService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn library(&self) -> LibraryService<'_> {
        LibraryService { runtime: self }
    }
}

impl LibraryService<'_> {
    async fn effective_for(&self, project_path: &str) -> Result<EffectiveConfig> {
        let loaded = self.runtime.config.load().await?;
        let thoughts = loaded
            .config
            .thoughts
            .as_ref()
            .ok_or(CoreError::ThoughtsNotConfigured)?;
        Ok(thoughts.effective_config_for(project_path))
    }

    async fn root_for_doc(&self, abs: &Path) -> Result<ThoughtsRoot> {
        let loaded = self.runtime.config.load().await?;
        thoughts_roots(&loaded.config, &self.runtime.environment.home_dir)
            .into_iter()
            .find(|r| abs.starts_with(&r.root))
            .ok_or_else(|| CoreError::DocOutsideRoots {
                path: abs.display().to_string(),
            })
    }

    async fn write_and_reindex(
        &self,
        abs: PathBuf,
        root: ThoughtsRoot,
        content: String,
    ) -> Result<DocMeta> {
        let index = self.runtime.index.clone();
        let id = blocking(move || {
            replace_doc_file(&abs, &content)?;
            let written = index.upsert_path(&root, &abs);
            Ok(written.or_else(|| index.resolve_id(&abs.to_string_lossy())))
        })
        .await?;

        let id = id.ok_or(CoreError::DocNotIndexable)?;
        let meta = self
            .runtime
            .index
            .get(&id)
            .ok_or_else(|| CoreError::DocNotIndexed { id: id.clone() })?;
        let meta = self.mark_saved(meta).await?;
        let _ = self
            .runtime
            .events
            .send(RuntimeEvent::ThoughtsIndexUpdated {
                update: ThoughtsIndexUpdateKind::Updated,
                ids: vec![id],
            });
        Ok(meta)
    }

    /// A document id is a path, but not necessarily the spelling the index
    /// holds it under: a caller may hand over an uncanonicalized one.
    pub fn resolve_path(&self, id: &str) -> Result<PathBuf> {
        let resolved = self
            .runtime
            .index
            .resolve_id(id)
            .ok_or_else(|| CoreError::DocNotIndexed { id: id.to_string() })?;
        self.runtime
            .index
            .doc_path(&resolved)
            .ok_or(CoreError::DocNotIndexed { id: resolved })
    }

    fn indexed_id(&self, id: &str) -> Result<String> {
        self.runtime
            .index
            .resolve_id(id)
            .ok_or_else(|| CoreError::DocNotIndexed { id: id.to_string() })
    }

    fn announce_read_state(&self, id: String) {
        let _ = self.runtime.events.send(RuntimeEvent::DocStateChanged {
            ids: vec![id],
            change: DocStateChange::Read,
        });
    }

    /// The user's own save, even a no-op one, is never news to them; its attribution survives it.
    async fn mark_saved(&self, mut meta: DocMeta) -> Result<DocMeta> {
        let hash =
            self.runtime
                .index
                .content_hash(&meta.id)
                .ok_or_else(|| CoreError::DocNotIndexed {
                    id: meta.id.clone(),
                })?;
        let db = self.runtime.db.clone();
        let (id, mtime_ms, size) = (meta.id.clone(), meta.mtime_ms, meta.size_bytes);
        meta.agent = blocking(move || {
            db.mark_doc_read(&id, mtime_ms, hash, size)?;
            Ok(db.doc_agents()?.remove(&id))
        })
        .await?;
        meta.unread = false;
        Ok(meta)
    }

    pub async fn query(&self, query: ThoughtQuery) -> Result<QueryResult> {
        ensure_running(self.runtime)?;
        let index = self.runtime.index.clone();
        let db = self.runtime.db.clone();
        blocking(move || {
            let reads = db.doc_read_state()?;
            // The whole table, not an `IN` list an unbounded query could push past SQLite's limit.
            let mut agents = db.doc_agents()?;
            let mut result = index.query_with(&query, |meta, hash| reads.is_unread(meta, hash));
            for item in &mut result.items {
                item.agent = agents.remove(&item.id);
            }
            Ok(result)
        })
        .await
    }

    pub async fn counts(
        &self,
        project: Option<String>,
        filters: ThoughtQuery,
    ) -> Result<DocCounts> {
        ensure_running(self.runtime)?;
        let index = self.runtime.index.clone();
        let db = self.runtime.db.clone();
        blocking(move || {
            let reads = db.doc_read_state()?;
            Ok(index.counts(project.as_deref(), &filters, |meta, hash| {
                reads.is_unread(meta, hash)
            }))
        })
        .await
    }

    pub async fn mark_read(&self, id: &str) -> Result<()> {
        ensure_running(self.runtime)?;
        let id = self.indexed_id(id)?;
        let index = &self.runtime.index;
        let (meta, hash) = index
            .get(&id)
            .zip(index.content_hash(&id))
            .ok_or_else(|| CoreError::DocNotIndexed { id: id.clone() })?;
        let db = self.runtime.db.clone();
        let read_id = id.clone();
        blocking(move || db.mark_doc_read(&read_id, meta.mtime_ms, hash, meta.size_bytes)).await?;
        self.announce_read_state(id);
        Ok(())
    }

    pub async fn mark_unread(&self, id: &str) -> Result<()> {
        ensure_running(self.runtime)?;
        let id = self.indexed_id(id)?;
        let db = self.runtime.db.clone();
        let unread_id = id.clone();
        blocking(move || db.mark_doc_unread(&unread_id)).await?;
        self.announce_read_state(id);
        Ok(())
    }

    pub async fn get(&self, id: &str) -> Result<Document> {
        ensure_running(self.runtime)?;
        let resolved = match self.runtime.index.resolve_for_read(id) {
            Some(resolved) => Some(resolved),
            None => {
                let abs = PathBuf::from(id);
                if let Ok(root) = self.root_for_doc(&abs).await {
                    let index = self.runtime.index.clone();
                    blocking(move || Ok(index.upsert_path(&root, &abs)))
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                }
            }
        };
        if let Some(resolved) = resolved
            && let Some(mut meta) = self.runtime.index.get(&resolved)
        {
            let hash = self.runtime.index.content_hash(&resolved);
            let db = self.runtime.db.clone();
            let doc = meta.clone();
            let (unread, agent) = blocking(move || {
                let unread = match hash {
                    Some(hash) => db.doc_read_state()?.is_unread(&doc, hash),
                    None => false,
                };
                Ok((unread, db.doc_agents()?.remove(&doc.id)))
            })
            .await?;
            meta.unread = unread;
            meta.agent = agent;
            let path = PathBuf::from(&resolved);
            let content = tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| io_context("read doc", e))?;
            let mtime_ms = file_mtime_ms(&path);
            return Ok(document_from(meta, content, mtime_ms));
        }

        let abs = PathBuf::from(id);
        if !abs
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            return Err(CoreError::DocNotIndexed { id: id.to_string() });
        }
        let content = tokio::fs::read_to_string(&abs)
            .await
            .map_err(|_| CoreError::DocNotIndexed { id: id.to_string() })?;
        let meta = unindexed_meta(&abs, &content);
        let mtime_ms = file_mtime_ms(&abs);
        Ok(document_from(meta, content, mtime_ms))
    }

    pub async fn save(&self, id: &str, content: String, base_mtime_ms: f64) -> Result<DocMeta> {
        ensure_running(self.runtime)?;
        let abs = self.resolve_path(id)?;
        ensure_not_stale(&abs, base_mtime_ms)?;
        let root = self.root_for_doc(&abs).await?;
        self.write_and_reindex(abs, root, content).await
    }

    pub async fn patch_frontmatter(
        &self,
        id: &str,
        patch: FmPatch,
        base_mtime_ms: f64,
    ) -> Result<DocMeta> {
        ensure_running(self.runtime)?;
        let abs = self.resolve_path(id)?;
        ensure_not_stale(&abs, base_mtime_ms)?;
        let original = tokio::fs::read_to_string(&abs)
            .await
            .map_err(|e| io_context("read doc", e))?;

        let patched = patch_frontmatter(&original, &patch)?;

        let root = self.root_for_doc(&abs).await?;
        self.write_and_reindex(abs, root, patched).await
    }

    pub async fn save_parts(
        &self,
        id: &str,
        body: String,
        edit: FrontmatterEdit,
        base_mtime_ms: f64,
    ) -> Result<DocMeta> {
        ensure_running(self.runtime)?;
        let abs = self.resolve_path(id)?;
        ensure_not_stale(&abs, base_mtime_ms)?;
        let original = tokio::fs::read_to_string(&abs)
            .await
            .map_err(|e| io_context("read doc", e))?;
        let composed = compose(&original, &body, &edit)?;
        if composed == original {
            // No write: bytes, mtime and the watcher stay put.
            let key = abs.to_string_lossy().into_owned();
            let meta = self
                .runtime
                .index
                .get(&key)
                .ok_or(CoreError::DocNotIndexed { id: key })?;
            let meta = self.mark_saved(meta).await?;
            self.announce_read_state(meta.id.clone());
            return Ok(meta);
        }
        let root = self.root_for_doc(&abs).await?;
        self.write_and_reindex(abs, root, composed).await
    }

    pub async fn resolve_related(&self, id: &str, values: Vec<String>) -> Result<Vec<RelatedLink>> {
        ensure_running(self.runtime)?;
        let abs = self.resolve_path(id)?;
        let key = abs.to_string_lossy().into_owned();
        let source = self
            .runtime
            .index
            .get(&key)
            .ok_or_else(|| CoreError::DocNotIndexed { id: key.clone() })?;
        let root = self.root_for_doc(&abs).await?;
        let index = self.runtime.index.clone();
        blocking(move || {
            let docs = index.query(&ThoughtQuery::default()).items;
            Ok(related::resolve(&source, &root, &values, &docs, |p| {
                index.resolve_id(&p.to_string_lossy())
            }))
        })
        .await
    }

    pub async fn create(&self, req: CreateDocumentRequest) -> Result<DocMeta> {
        ensure_running(self.runtime)?;
        let loaded = self.runtime.config.load().await?;
        let thoughts = loaded
            .config
            .thoughts
            .as_ref()
            .ok_or(CoreError::ThoughtsNotConfigured)?;

        let (effective, mapped_name) = match (&req.project_repo_path, req.scope.as_str()) {
            (_, "global") | (None, _) => (thoughts.effective_config_for(""), None),
            (Some(repo), _) => {
                let eff = thoughts.effective_config_for(repo);
                let mapped = eff.mapped_name.clone();
                if mapped.is_none() {
                    return Err(CoreError::ProjectNotFound { path: repo.clone() });
                }
                (eff, mapped)
            }
        };

        let root = effective
            .backend
            .thoughts_root(&self.runtime.environment.home_dir)
            .ok_or_else(|| CoreError::BackendNotFilesystem {
                backend: effective.backend.kind().as_str().to_string(),
            })?;

        let (repos_dir, global_dir) = match &effective.backend {
            BackendConfig::Git(g) => (g.repos_dir.clone(), g.global_dir.clone()),
            BackendConfig::Obsidian(o) => (o.repos_dir.clone(), o.global_dir.clone()),
            _ => unreachable!("thoughts_root() returned Some for a flat-list backend"),
        };
        let area_dir = match req.scope.as_str() {
            "shared" | "global" => "shared".to_string(),
            _ => effective.user.clone(),
        };
        let type_dir = DocType::try_parse(&req.doc_type)
            .unwrap_or(DocType::Note)
            .dir_name();
        let dir = if req.scope == "global" {
            root.join(&global_dir).join(&area_dir).join(type_dir)
        } else {
            let mapped = mapped_name.as_deref().unwrap_or_default();
            root.join(&repos_dir)
                .join(mapped)
                .join(&area_dir)
                .join(type_dir)
        };

        let template = DocTemplate {
            title: req.title,
            doc_type: req.doc_type,
            date: req.date,
            ticket: req.ticket,
            project: mapped_name,
            scope: req.scope,
            author: effective.user,
            tags: req.tags,
        };
        let doc = new_doc(&template);
        if doc.file_name.contains(['/', '\\']) {
            return Err(CoreError::DocOutsideRoots {
                path: doc.file_name,
            });
        }

        let abs = dir.join(&doc.file_name);
        if abs.exists() {
            return Err(CoreError::DocExists {
                path: abs.display().to_string(),
            });
        }
        if let BackendConfig::Git(_) = &effective.backend {
            let (root, folders) = (root.clone(), [dir.clone()]);
            blocking(move || crate::thoughts_repo::refuse_missing(&root, &folders)).await?;
        }
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| io_context("create doc dir", e))?;

        let root_info = self.root_for_doc(&abs).await?;
        self.write_and_reindex(abs, root_info, doc.content).await
    }

    pub async fn thoughts_git_status(&self, project_path: &str) -> Result<ThoughtsRepoStatus> {
        ensure_running(self.runtime)?;
        let effective = self.effective_for(project_path).await?;

        match &effective.backend {
            BackendConfig::Git(_) => {}
            other => {
                return Err(CoreError::BackendNotGit {
                    backend: other.kind().as_str().to_string(),
                });
            }
        }
        // `hyprlayer thoughts sync` refuses a repository that was never mapped.
        if effective.mapped_name.is_none() {
            return Err(CoreError::ThoughtsNotConfigured);
        }
        let root = effective
            .backend
            .thoughts_root(&self.runtime.environment.home_dir)
            .ok_or(CoreError::ThoughtsRepoMissing)?;

        blocking(move || gitops::thoughts_repo_status(&root)).await
    }
}
