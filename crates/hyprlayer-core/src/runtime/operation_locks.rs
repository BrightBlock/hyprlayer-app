use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, Weak};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::store::Workstream;

pub(crate) type HeldWorkstream = (Workstream, OwnedMutexGuard<()>);

/// Per-key async mutexes for workstream lifecycle transactions, keyed by
/// project path and by workstream id. Entries are held only by `Weak`
/// references between checkouts, so a project or workstream that stops being
/// touched does not pin a mutex in memory forever; the map itself keeps
/// growing (dead `Weak`s are pruned lazily on the next checkout for the same
/// key), which is the cheap side of the trade.
///
/// Lock ordering is always project key, then workstream id — every caller
/// that needs both goes through [`WorkstreamLocks::lock_pair`] so the order
/// is enforced in one place rather than re-derived at each call site.
#[derive(Default)]
pub(crate) struct WorkstreamLocks {
    // WHY: a resume holds its terminal's lock while it waits for the workstream's, so the terminal's
    // always comes first: waiting for it with a project's or workstream's lock held can hang both.
    terminals: StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    projects: StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    workstreams: StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
}

fn checkout(
    registry: &StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    key: &str,
) -> Arc<AsyncMutex<()>> {
    let mut map = registry.lock().expect("lock registry mutex poisoned");
    if let Some(existing) = map.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(AsyncMutex::new(()));
    map.insert(key.to_string(), Arc::downgrade(&created));
    map.retain(|_, weak| weak.strong_count() > 0);
    created
}

/// Per-store async mutexes for skill installs, removes and restores, keyed by the
/// canonical path of the store's owning directory (ADR-0010).
#[derive(Default)]
pub(crate) struct SkillLocks {
    stores: StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
}

impl SkillLocks {
    pub(crate) async fn lock(&self, key: &Path) -> OwnedMutexGuard<()> {
        checkout(&self.stores, &key.to_string_lossy())
            .lock_owned()
            .await
    }

    pub(crate) fn try_lock(&self, key: &Path) -> Option<OwnedMutexGuard<()>> {
        checkout(&self.stores, &key.to_string_lossy())
            .try_lock_owned()
            .ok()
    }
}

/// Holds both guards for the lifetime of a locked workstream operation. The
/// workstream guard is optional because a handful of protected operations
/// (an in-place create before its row exists, for instance) have only a
/// project key to lock against.
pub(crate) struct WorkstreamLockGuard {
    _project: OwnedMutexGuard<()>,
    _workstream: Option<OwnedMutexGuard<()>>,
}

// WHY: not reentrant, so whatever needs it held takes this instead of locking again.
pub(crate) struct TerminalLock {
    terminal_id: String,
    _held: OwnedMutexGuard<()>,
}

impl TerminalLock {
    pub(crate) fn terminal_id(&self) -> &str {
        &self.terminal_id
    }
}

impl WorkstreamLocks {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn lock_terminal(&self, terminal_id: &str) -> TerminalLock {
        TerminalLock {
            terminal_id: terminal_id.to_string(),
            _held: checkout(&self.terminals, terminal_id).lock_owned().await,
        }
    }

    /// Locks only the project key. Used for the one-active-in-place guard,
    /// which runs before the workstream it might create has an id.
    pub(crate) async fn lock_project(&self, project_key: &str) -> WorkstreamLockGuard {
        let project = checkout(&self.projects, project_key).lock_owned().await;
        WorkstreamLockGuard {
            _project: project,
            _workstream: None,
        }
    }

    /// Safe outside `lock_pair`'s order only because its holder never then takes a project lock.
    pub(crate) async fn lock_workstream(&self, workstream_id: &str) -> OwnedMutexGuard<()> {
        checkout(&self.workstreams, workstream_id)
            .lock_owned()
            .await
    }

    /// Locks the project key, then the workstream id, in that order — the
    /// one ordering every protected workstream operation uses, so two
    /// operations that both need both locks can never deadlock against each
    /// other.
    pub(crate) async fn lock_pair(
        &self,
        project_key: &str,
        workstream_id: &str,
    ) -> WorkstreamLockGuard {
        let project = checkout(&self.projects, project_key).lock_owned().await;
        let workstream = checkout(&self.workstreams, workstream_id)
            .lock_owned()
            .await;
        WorkstreamLockGuard {
            _project: project,
            _workstream: Some(workstream),
        }
    }
}
