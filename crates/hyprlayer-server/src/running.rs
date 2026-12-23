use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle};

#[derive(Default)]
pub(crate) struct RunningRequests {
    tasks: Mutex<HashMap<u64, AbortHandle>>,
    next: AtomicU64,
    ending: AtomicBool,
    changed: Notify,
}

struct Entry {
    running: Arc<RunningRequests>,
    id: u64,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.running.tasks().remove(&self.id);
        self.running.changed.notify_waiters();
    }
}

impl RunningRequests {
    fn tasks(&self) -> MutexGuard<'_, HashMap<u64, AbortHandle>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all_finished(&self) -> bool {
        self.tasks().values().all(AbortHandle::is_finished)
    }

    pub(crate) fn spawn<F>(self: &Arc<Self>, task: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            running: self.clone(),
            id,
        };
        let handle = tokio::spawn(async move {
            let _entry = entry;
            task.await
        });
        let mut tasks = self.tasks();
        // WHY: a stop that already took its snapshot would miss this task.
        if self.ending.load(Ordering::SeqCst) {
            handle.abort();
        }
        // WHY: a task can end before its insert below, leaving an entry its drop no longer removes.
        tasks.retain(|_, task| !task.is_finished());
        tasks.insert(id, handle.abort_handle());
        handle
    }

    pub(crate) async fn end(&self, within: Duration) {
        let aborted: Vec<AbortHandle> = {
            let tasks = self.tasks();
            self.ending.store(true, Ordering::SeqCst);
            tasks
                .values()
                .filter(|task| !task.is_finished())
                .cloned()
                .collect()
        };
        if aborted.is_empty() {
            return;
        }
        tracing::info!("stopping: ending {} running request(s)", aborted.len());
        aborted.iter().for_each(AbortHandle::abort);
        let _ = tokio::time::timeout(within, async {
            loop {
                let notified = self.changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.all_finished() {
                    return;
                }
                notified.await;
            }
        })
        .await;
        let left = self.tasks().values().filter(|t| !t.is_finished()).count();
        if left > 0 {
            tracing::warn!("{left} request(s) did not end within {within:?}");
        }
    }
}
