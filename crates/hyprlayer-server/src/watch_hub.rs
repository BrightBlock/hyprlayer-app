use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyprlayer_core::HyprlayerRuntime;
use hyprlayer_core::store::now_ms;
use hyprlayer_models::{RuntimeEvent, WatchSnapshot};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::VERSION;
use crate::events::Clients;

const COALESCE_OPEN: Duration = Duration::from_millis(250);
const CADENCE_CLOSED: Duration = Duration::from_millis(1000);
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(5);
const STALE_NOW_MS: f64 = 1000.0;

#[derive(Clone, Default)]
pub(crate) struct WatchHub {
    inner: Arc<Mutex<HubInner>>,
    open_changed: Arc<Notify>,
}

#[derive(Default)]
struct HubInner {
    readers: HashMap<u64, (u64, bool)>,
    tx: Option<watch::Sender<Option<Arc<WatchSnapshot>>>>,
    task: Option<AbortHandle>,
}

pub(crate) struct WatchReader {
    stream_id: u64,
    rx: watch::Receiver<Option<Arc<WatchSnapshot>>>,
    hub: WatchHub,
    last_sent: Option<Arc<WatchSnapshot>>,
}

impl Drop for WatchReader {
    fn drop(&mut self) {
        let mut inner = self.hub.lock();
        let was_open = inner
            .readers
            .remove(&self.stream_id)
            .is_some_and(|(_, open)| open);
        if inner.readers.is_empty() {
            if let Some(task) = inner.task.take() {
                task.abort();
            }
            inner.tx = None;
        } else if was_open {
            self.hub.open_changed.notify_one();
        }
    }
}

impl WatchReader {
    pub(crate) async fn next_snapshot(&mut self) -> Option<WatchSnapshot> {
        loop {
            if let Some(snap) = self.rx.borrow_and_update().clone() {
                let changed = self
                    .last_sent
                    .as_ref()
                    .is_none_or(|prev| !prev.same_state(&snap));
                if changed {
                    let first = self.last_sent.is_none();
                    self.last_sent = Some(snap.clone());
                    let mut out = (*snap).clone();
                    if first {
                        let now = now_ms();
                        if now - out.server_now > STALE_NOW_MS {
                            out.server_now = now;
                        }
                    }
                    return Some(out);
                }
            }
            if self.rx.changed().await.is_err() {
                return None;
            }
        }
    }
}

impl WatchHub {
    pub(crate) fn join(
        &self,
        stream_id: u64,
        conn: u64,
        open: bool,
        runtime: Arc<HyprlayerRuntime>,
        clients: Clients,
        started_at: f64,
    ) -> WatchReader {
        let mut inner = self.lock();
        inner.readers.insert(stream_id, (conn, open));
        let rx = match &inner.tx {
            Some(tx) => {
                if open {
                    self.open_changed.notify_one();
                }
                tx.subscribe()
            }
            None => {
                let (tx, rx) = watch::channel(None);
                // WHY: subscribe before the first build so a change during it lands in snapshot 1 or 2.
                let events = runtime.subscribe();
                let attended = clients.subscribe_attended();
                let hub = self.clone();
                let sender = tx.clone();
                let handle = tokio::spawn(async move {
                    run_hub(hub, runtime, clients, started_at, events, attended, sender).await;
                });
                inner.tx = Some(tx);
                inner.task = Some(handle.abort_handle());
                rx
            }
        };
        WatchReader {
            stream_id,
            rx,
            hub: self.clone(),
            last_sent: None,
        }
    }

    pub(crate) fn set_open(&self, conn: u64, stream_id: u64, open: bool) {
        let mut inner = self.lock();
        if let Some((owner, current)) = inner.readers.get_mut(&stream_id)
            && *owner == conn
            && *current != open
        {
            *current = open;
            self.open_changed.notify_one();
        }
    }

    fn any_open(&self) -> bool {
        self.lock().readers.values().any(|(_, open)| *open)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn is_relevant(event: &RuntimeEvent) -> bool {
    matches!(
        event,
        RuntimeEvent::ProjectsChanged
            | RuntimeEvent::WorkstreamsChanged { .. }
            | RuntimeEvent::LeadQueueChanged { .. }
            | RuntimeEvent::LeadThreadsChanged { .. }
            | RuntimeEvent::MergeLineChanged { .. }
            | RuntimeEvent::SessionLifecycle { .. }
            | RuntimeEvent::SessionWorking { .. }
            | RuntimeEvent::SessionGlance { .. }
            | RuntimeEvent::GoalChanged { .. }
            | RuntimeEvent::PtyAgentChanged { .. }
            | RuntimeEvent::SettingsChanged
    )
}

fn wake_delay(next_expiry_ms: Option<f64>, last_failed: bool) -> Option<Duration> {
    if last_failed {
        return Some(RETRY_AFTER_FAILURE);
    }
    let at = next_expiry_ms?;
    let remaining_ms = (at - now_ms()).max(1.0);
    Some(Duration::from_millis(remaining_ms.ceil() as u64))
}

async fn build_and_publish(
    runtime: &HyprlayerRuntime,
    clients: &Clients,
    started_at: f64,
    tx: &watch::Sender<Option<Arc<WatchSnapshot>>>,
    last_published: &mut Option<Arc<WatchSnapshot>>,
    next_expiry_ms: &mut Option<f64>,
    last_failed: &mut bool,
) {
    let attended = !clients.is_unattended();
    match runtime
        .watch()
        .snapshot(VERSION.to_string(), started_at, attended)
        .await
    {
        Ok(build) => {
            *last_failed = false;
            *next_expiry_ms = build.next_expiry_ms;
            let changed = last_published
                .as_ref()
                .is_none_or(|prev| !prev.same_state(&build.snapshot));
            if changed {
                let snap = Arc::new(build.snapshot);
                *last_published = Some(snap.clone());
                let _ = tx.send(Some(snap));
            }
        }
        Err(e) => {
            if !*last_failed {
                *last_failed = true;
                tracing::warn!("watch snapshot build failed: {e}");
            }
        }
    }
}

async fn wait_for_dirty(
    events: &mut broadcast::Receiver<RuntimeEvent>,
    attended: &mut watch::Receiver<bool>,
    next_expiry_ms: Option<f64>,
    last_failed: bool,
) -> bool {
    let mut wake =
        wake_delay(next_expiry_ms, last_failed).map(|delay| Box::pin(tokio::time::sleep(delay)));
    loop {
        tokio::select! {
            recv = events.recv() => match recv {
                Ok(event) if is_relevant(&event) => return true,
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => return true,
                Err(RecvError::Closed) => return false,
            },
            res = attended.changed() => return res.is_ok(),
            () = async {
                match wake.as_mut() {
                    Some(sleep) => sleep.await,
                    None => std::future::pending::<()>().await,
                }
            } => return true,
        }
    }
}

async fn wait_coalesce(
    hub: &WatchHub,
    events: &mut broadcast::Receiver<RuntimeEvent>,
    attended: &mut watch::Receiver<bool>,
    last_build: Instant,
    dirty_at: Instant,
) -> bool {
    loop {
        let cadence = if hub.any_open() {
            COALESCE_OPEN
        } else {
            CADENCE_CLOSED
        };
        let deadline = (last_build + cadence).max(dirty_at + COALESCE_OPEN);
        if Instant::now() >= deadline {
            return true;
        }
        let sleep = tokio::time::sleep_until(deadline);
        tokio::pin!(sleep);
        tokio::select! {
            () = &mut sleep => return true,
            () = hub.open_changed.notified() => continue,
            recv = events.recv() => match recv {
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return false,
            },
            res = attended.changed() => {
                if res.is_err() {
                    return false;
                }
            }
        }
    }
}

async fn run_hub(
    hub: WatchHub,
    runtime: Arc<HyprlayerRuntime>,
    clients: Clients,
    started_at: f64,
    mut events: broadcast::Receiver<RuntimeEvent>,
    mut attended: watch::Receiver<bool>,
    tx: watch::Sender<Option<Arc<WatchSnapshot>>>,
) {
    let mut last_published: Option<Arc<WatchSnapshot>> = None;
    let mut next_expiry_ms: Option<f64> = None;
    let mut last_failed = false;

    build_and_publish(
        &runtime,
        &clients,
        started_at,
        &tx,
        &mut last_published,
        &mut next_expiry_ms,
        &mut last_failed,
    )
    .await;
    let mut last_build = Instant::now();

    while wait_for_dirty(&mut events, &mut attended, next_expiry_ms, last_failed).await {
        let dirty_at = Instant::now();
        if !wait_coalesce(&hub, &mut events, &mut attended, last_build, dirty_at).await {
            break;
        }
        build_and_publish(
            &runtime,
            &clients,
            started_at,
            &tx,
            &mut last_published,
            &mut next_expiry_ms,
            &mut last_failed,
        )
        .await;
        last_build = Instant::now();
    }
}
