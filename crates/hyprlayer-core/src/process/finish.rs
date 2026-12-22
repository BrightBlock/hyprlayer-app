use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::time::Instant;

pub(super) const STOP_WINDOW: Duration = Duration::from_secs(8);

struct Runs {
    live: AtomicUsize,
    idle: Notify,
    stop: watch::Sender<Option<Instant>>,
    end: watch::Sender<bool>,
}

static RUNS: LazyLock<Runs> = LazyLock::new(|| Runs {
    live: AtomicUsize::new(0),
    idle: Notify::new(),
    stop: watch::channel(None).0,
    end: watch::channel(false).0,
});

pub(super) struct Live;

impl Live {
    pub(super) fn new() -> Self {
        RUNS.live.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if RUNS.live.fetch_sub(1, Ordering::SeqCst) == 1 {
            RUNS.idle.notify_waiters();
        }
    }
}

pub(super) fn stopping() -> bool {
    RUNS.stop.borrow().is_some()
}

pub(super) fn stop_watch() -> watch::Receiver<Option<Instant>> {
    RUNS.stop.subscribe()
}

pub(super) async fn ended() {
    let mut end = RUNS.end.subscribe();
    let _ = end.wait_for(|ended| *ended).await;
}

pub(super) fn deadline(own: Instant, window: Option<Duration>, stop: Option<Instant>) -> Instant {
    match (window, stop) {
        (Some(window), Some(at)) => own.min(at + window),
        _ => own,
    }
}

// WHY: a stop no longer kills what its requests started. Each run keeps its window to finish, since
// a `git` killed mid-write leaves `index.lock` or a half-done rebase in the user's repo.
pub fn begin_stop() {
    RUNS.stop.send_replace(Some(Instant::now()));
}

pub fn end_runs() {
    RUNS.end.send_replace(true);
}

static FINISHING: OnceLock<PathBuf> = OnceLock::new();
static HELD: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn open(lock: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)
}

pub fn finishing_lock(lock: PathBuf) {
    let _ = FINISHING.set(lock);
}

// WHY: held from the profile's release until this process exits, so the next server can tell a git
// lock this process's runs still hold from a stale one.
pub fn hold_finishing() {
    let held = FINISHING
        .get()
        .and_then(|lock| open(lock).ok())
        .filter(|file| file.try_lock().is_ok());
    *HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = held;
}

pub(super) fn another_finishing() -> bool {
    FINISHING
        .get()
        .and_then(|lock| open(lock).ok())
        .is_some_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

pub async fn finish_runs() -> usize {
    let left = RUNS.live.load(Ordering::SeqCst);
    loop {
        let idle = RUNS.idle.notified();
        tokio::pin!(idle);
        idle.as_mut().enable();
        if RUNS.live.load(Ordering::SeqCst) == 0 {
            return left;
        }
        idle.await;
    }
}
