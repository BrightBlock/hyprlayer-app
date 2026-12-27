use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use notify::event::{AccessKind, AccessMode, ModifyKind, RemoveKind};
use notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache, new_debouncer,
};

use super::indexer::{ThoughtsIndex, is_ignored_component};
use super::roots::{RootCanon, ThoughtsRoot, canon_roots, rebase_onto_roots};
use super::spelling::{self, NAMES_IGNORE_CASE};
use crate::error::{CoreError, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum IndexEvent {
    Updated { ids: Vec<String> },
    Removed { ids: Vec<String> },
    Rescanned,
}

type FsDebouncer = Debouncer<RecommendedWatcher, RecommendedCache>;

pub struct WatchHandle {
    debouncer: Arc<Mutex<FsDebouncer>>,
    watched: Arc<Mutex<Watches>>,
}

impl WatchHandle {
    /// Returns once the OS watches are closed; a drop only asks the watcher thread to close them,
    /// and Windows refuses to rename a directory while one is open.
    pub fn release(self) {
        let mut watched = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        let mut debouncer = self
            .debouncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (path, _) in watched.drain(..) {
            let _ = debouncer.unwatch(&path);
        }
        // The watcher thread answers this after the unwatches queued ahead of it.
        let _ = debouncer.configure(notify::Config::default());
    }

    // WHY: a drop does not wait for the batch the debouncer's thread is handling.
    pub fn stop(self) {
        if let Some(debouncer) = Arc::into_inner(self.debouncer) {
            debouncer
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .stop();
        }
    }
}

impl std::fmt::Debug for WatchHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchHandle").finish_non_exhaustive()
    }
}

pub fn watch_roots(
    index: Arc<ThoughtsIndex>,
    roots: Vec<ThoughtsRoot>,
    on_event: Box<dyn Fn(IndexEvent) + Send + Sync>,
) -> Result<WatchHandle> {
    let watched = canon_roots(&roots);

    let mut debouncer = new_debouncer(
        Duration::from_millis(300),
        None,
        move |result: DebounceEventResult| match result {
            Ok(events) => handle_batch(&index, &watched, on_event.as_ref(), events),
            Err(errors) => {
                for err in errors {
                    tracing::warn!(error = %err, "thoughts watcher error");
                }
            }
        },
    )
    .map_err(notify_to_core)?;

    for root in &roots {
        if !root.root.is_dir() {
            tracing::warn!(root = %root.root.display(), "thoughts root missing, not watching");
            continue;
        }
        let plan = watch_plan(&root.root, &|dir| {
            dir.file_name().is_some_and(|n| n == ".git")
        });
        apply_plan(&mut debouncer, plan)?;
    }

    Ok(WatchHandle {
        debouncer: Arc::new(Mutex::new(debouncer)),
        watched: Arc::default(),
    })
}

pub fn watch_worktree(
    worktree: &Path,
    git_dir: &Path,
    on_change: Box<dyn Fn() + Send + Sync>,
) -> Result<WatchHandle> {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let worktree = canonical(worktree);
    let repo = git2::Repository::open(&worktree).ok();
    let mut tracked = repo.as_ref().map(tracked_paths).unwrap_or_default();
    let roots = Roots {
        git_dir: canonical(git_dir),
        common: canonical(
            &repo
                .as_ref()
                .map_or_else(|| git_dir.to_path_buf(), crate::gitops::common_dir),
        ),
        worktree,
    };

    let prune = |dir: &Path| prunes_worktree_dir(&roots.worktree, repo.as_ref(), &tracked, dir);
    let mut plan = watch_plan(&roots.worktree, &prune);
    let mut extras = Vec::new();
    if roots.worktree.join(".git").is_file() {
        extras.push((roots.git_dir.clone(), RecursiveMode::Recursive));
    }
    extras.push((roots.common.join("refs"), RecursiveMode::Recursive));
    extras.push((roots.common.clone(), RecursiveMode::NonRecursive));
    for (path, mode) in extras {
        if path.is_dir() && !covers(&plan, &path, mode) {
            plan.push((path, mode));
        }
    }

    // The handler adds watches through the debouncer that owns it; a strong ref would be a cycle.
    let slot: Arc<OnceLock<Weak<Mutex<FsDebouncer>>>> = Arc::default();
    let own = slot.clone();
    let watched = Arc::new(Mutex::new(plan.clone()));
    let handler_watched = watched.clone();
    let mut debouncer = new_debouncer(
        Duration::from_millis(300),
        None,
        move |result: DebounceEventResult| {
            let Ok(events) = result else {
                return;
            };
            if let (Some(repo), Some(debouncer)) =
                (repo.as_ref(), own.get().and_then(Weak::upgrade))
            {
                let mut watched = handler_watched
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                follow_tracked(
                    &events,
                    repo,
                    &roots,
                    &mut tracked,
                    &mut watched,
                    &debouncer,
                );
            }
            let relevant = events
                .iter()
                .filter(|e| signals_change(&e.kind))
                .flat_map(|e| e.paths.iter())
                .any(|p| is_relevant_change(&roots, &tracked, p));
            if relevant {
                on_change();
            }
        },
    )
    .map_err(notify_to_core)?;
    apply_plan(&mut debouncer, plan)?;
    let debouncer = Arc::new(Mutex::new(debouncer));
    let _ = slot.set(Arc::downgrade(&debouncer));
    Ok(WatchHandle { debouncer, watched })
}

fn follow_tracked(
    events: &[DebouncedEvent],
    repo: &git2::Repository,
    roots: &Roots,
    tracked: &mut HashSet<PathBuf>,
    watched: &mut Watches,
    debouncer: &Mutex<FsDebouncer>,
) {
    let paths = |kind: fn(&EventKind) -> bool| {
        events
            .iter()
            .filter(move |e| kind(&e.kind))
            .flat_map(|e| e.paths.iter())
    };
    let created = |k: &EventKind| {
        matches!(
            k,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        )
    };
    let mut dirs: Vec<PathBuf> = paths(created)
        .filter(|p| {
            p.strip_prefix(&roots.worktree)
                .is_ok_and(|rel| tracked.contains(rel))
        })
        .cloned()
        .collect();
    let removed_dir = |k: &EventKind| matches!(k, EventKind::Remove(r) if *r != RemoveKind::File);
    for gone in paths(removed_dir).chain(&dirs) {
        watched.retain(|(w, _)| !w.starts_with(gone));
    }
    let index = roots.git_dir.join("index");
    if paths(signals_change).any(|p| *p == index) {
        let now = tracked_paths(repo);
        dirs.extend(now.difference(tracked).map(|rel| roots.worktree.join(rel)));
        *tracked = now;
    }
    if dirs.is_empty() {
        return;
    }
    let prune = |dir: &Path| prunes_worktree_dir(&roots.worktree, Some(repo), tracked, dir);
    let mut debouncer = debouncer.lock().unwrap_or_else(PoisonError::into_inner);
    dirs.sort_by_key(|d| d.components().count());
    for dir in dirs {
        if !dir.is_dir() || covers(watched, &dir, RecursiveMode::NonRecursive) {
            continue;
        }
        for (path, mode) in watch_plan(&dir, &prune) {
            if !covers(watched, &path, mode) && debouncer.watch(&path, mode).is_ok() {
                watched.push((path, mode));
            }
        }
    }
}

fn covers(watches: &Watches, path: &Path, mode: RecursiveMode) -> bool {
    watches.iter().any(|(p, m)| match m {
        RecursiveMode::Recursive => path.starts_with(p),
        RecursiveMode::NonRecursive => p == path && mode == RecursiveMode::NonRecursive,
    })
}

struct Roots {
    worktree: PathBuf,
    git_dir: PathBuf,
    common: PathBuf,
}

type Watches = Vec<(PathBuf, RecursiveMode)>;

fn watch_plan(root: &Path, prune: &dyn Fn(&Path) -> bool) -> Watches {
    let mut plan = Vec::new();
    if plan_dir(root, prune, &mut plan) {
        plan.push((root.to_path_buf(), RecursiveMode::Recursive));
    }
    plan
}

fn plan_dir(dir: &Path, prune: &dyn Fn(&Path) -> bool, out: &mut Watches) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };

    let mut pruned_any = false;
    let mut children: Vec<(PathBuf, bool)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let symlink = kind.is_symlink();
        if !kind.is_dir() && !(symlink && path.is_dir()) {
            continue;
        }
        if prune(&path) {
            pruned_any = true;
        } else {
            children.push((path, !symlink));
        }
    }

    let mut sub: Vec<(PathBuf, bool, Watches)> = Vec::new();
    for (path, descend) in children {
        let mut local = Vec::new();
        let clean = !descend || plan_dir(&path, prune, &mut local);
        sub.push((path, clean, local));
    }

    if !pruned_any && sub.iter().all(|(_, clean, _)| *clean) {
        return true;
    }
    out.push((dir.to_path_buf(), RecursiveMode::NonRecursive));
    for (path, clean, local) in sub {
        if clean {
            out.push((path, RecursiveMode::Recursive));
        } else {
            out.extend(local);
        }
    }
    false
}

fn apply_plan(debouncer: &mut FsDebouncer, plan: Watches) -> Result<()> {
    for (path, mode) in plan {
        debouncer.watch(&path, mode).map_err(notify_to_core)?;
    }
    Ok(())
}

fn prunes_worktree_dir(
    worktree: &Path,
    repo: Option<&git2::Repository>,
    tracked: &HashSet<PathBuf>,
    dir: &Path,
) -> bool {
    if dir.file_name().is_some_and(|n| n == ".git") {
        return false;
    }
    let rel = dir.strip_prefix(worktree).unwrap_or(dir);
    if tracked.contains(rel) {
        return false;
    }
    is_build_noise(rel) || repo.is_some_and(|r| r.is_path_ignored(dir).unwrap_or(false))
}

fn tracked_paths(repo: &git2::Repository) -> HashSet<PathBuf> {
    let mut paths = HashSet::new();
    let Ok(mut index) = repo.index() else {
        return paths;
    };
    let _ = index.read(false);
    for entry in index.iter() {
        let Ok(path) = std::str::from_utf8(&entry.path) else {
            continue;
        };
        let path = Path::new(path);
        if is_build_noise(path) {
            paths.insert(path.to_path_buf());
        }
        let mut cur = path.parent();
        while let Some(dir) = cur.filter(|d| !d.as_os_str().is_empty()) {
            if !paths.insert(dir.to_path_buf()) {
                break;
            }
            cur = dir.parent();
        }
    }
    paths
}

pub(crate) fn signals_change(kind: &EventKind) -> bool {
    !matches!(
        kind,
        EventKind::Access(
            AccessKind::Open(_) | AccessKind::Read | AccessKind::Close(AccessMode::Read)
        )
    )
}

fn is_relevant_change(roots: &Roots, tracked: &HashSet<PathBuf>, path: &Path) -> bool {
    if let Ok(rel) = path.strip_prefix(&roots.git_dir) {
        return is_git_status_signal(rel) || is_shared_ref(rel);
    }
    if let Ok(rel) = path.strip_prefix(&roots.common) {
        return is_shared_ref(rel);
    }
    let rel = path.strip_prefix(&roots.worktree).unwrap_or(path);
    if is_git_meta(rel) {
        return is_git_status_signal(rel);
    }
    !is_build_noise(rel)
        || tracked.contains(rel)
        || rel.parent().is_some_and(|dir| tracked.contains(dir))
}

fn is_shared_ref(rel: &Path) -> bool {
    rel.extension().is_none_or(|ext| ext != "lock")
        && (rel == Path::new("packed-refs")
            || rel.starts_with("refs/heads")
            || rel.starts_with("refs/remotes"))
}

fn is_git_meta(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, std::path::Component::Normal(os) if os == ".git"))
}

fn is_git_status_signal(path: &Path) -> bool {
    if path.extension().is_some_and(|ext| ext == "lock") {
        return false;
    }
    if path.ends_with("logs/HEAD") {
        return true;
    }
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some("index" | "HEAD" | "ORIG_HEAD" | "MERGE_HEAD")
    )
}

fn is_build_noise(path: &Path) -> bool {
    const NOISE: &[&str] = &[
        "node_modules",
        "target",
        "dist",
        "build",
        ".next",
        ".turbo",
        ".cache",
    ];
    path.components()
        .any(|c| matches!(c, std::path::Component::Normal(os) if NOISE.iter().any(|n| os == *n)))
}

fn handle_batch(
    index: &ThoughtsIndex,
    watched: &[RootCanon],
    on_event: &(dyn Fn(IndexEvent) + Send + Sync),
    events: Vec<DebouncedEvent>,
) {
    let mut need_rescan = false;
    let mut sweep_missing = false;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut appeared: HashSet<PathBuf> = HashSet::new();
    for event in &events {
        need_rescan |= event.need_rescan();
        if !signals_change(&event.kind) {
            continue;
        }
        if matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        ) {
            sweep_missing = true;
            appeared.extend(event.paths.iter().cloned());
        }
        for path in &event.paths {
            if seen.insert(path.clone()) {
                paths.push(path.clone());
            }
        }
    }

    if need_rescan {
        let roots: Vec<ThoughtsRoot> = watched.iter().map(|w| w.root.clone()).collect();
        index.full_scan(&roots);
        on_event(IndexEvent::Rescanned);
        return;
    }

    let mut updated: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut spellings = index.spellings();
    let mut walked: HashSet<PathBuf> = HashSet::new();
    let mut unmatched: HashSet<PathBuf> = HashSet::new();
    let entries: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let (root, local) = rebase_onto_roots(watched, &path)?;
            let on_disk = spellings.on_disk(&root.root, &local).and_then(|spelled| {
                std::fs::metadata(spelling::lookup_form(&spelled))
                    .ok()
                    .map(|meta| (spelled, meta))
            });
            Some((path, root, local, on_disk))
        })
        .collect();

    for (_, root, local, on_disk) in &entries {
        if on_disk.as_ref().is_none_or(|(spelled, _)| spelled != local) {
            let gone: Vec<String> = match index.remove_path(local) {
                Some(id) => vec![id],
                None => index.remove_subtree(local),
            };
            // WHY: an event can name another case of a doc's spelling, as a delete through it does.
            if gone.is_empty() && NAMES_IGNORE_CASE && may_hold_docs(&root.root, local) {
                unmatched.insert(local.clone());
            }
            removed.extend(gone);
        } else if NAMES_IGNORE_CASE
            && on_disk
                .as_ref()
                .is_some_and(|(spelled, _)| index.get(&spelled.to_string_lossy()).is_none())
            && may_hold_docs(&root.root, local)
        {
            unmatched.insert(local.clone());
        }
    }

    if sweep_missing || !unmatched.is_empty() {
        let roots: Vec<&Path> = watched.iter().map(|w| w.root.root.as_path()).collect();
        let stale = match sweep_missing {
            true => index.remove_missing(&roots),
            false => index.remove_respelled(&roots, &unmatched),
        };
        for id in stale {
            if !removed.contains(&id) {
                removed.push(id);
            }
        }
    }

    for (path, root, local, on_disk) in entries {
        match on_disk {
            Some((spelled, meta)) if meta.is_file() => {
                updated.extend(index.upsert_spelled(root, &spelled));
            }
            // WHY: a directory renamed into place raises one event, for itself; and inotify watches a new one
            // only once its create is read, so files written in the meantime raise none.
            Some((spelled, meta))
                if meta.is_dir()
                    && (spelled != local || appeared.contains(&path))
                    && walked.insert(spelled.clone()) =>
            {
                updated.extend(index.upsert_subtree(root, &spelled));
            }
            _ => {}
        }
    }

    if !updated.is_empty() {
        on_event(IndexEvent::Updated { ids: updated });
    }
    if !removed.is_empty() {
        on_event(IndexEvent::Removed { ids: removed });
    }
}

fn may_hold_docs(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rel| {
        rel.components()
            .all(|c| !is_ignored_component(&c.as_os_str().to_string_lossy()))
    })
}

pub(crate) fn notify_to_core(err: notify::Error) -> CoreError {
    CoreError::Io(std::io::Error::other(err))
}
