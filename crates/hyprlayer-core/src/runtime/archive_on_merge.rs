use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hyprlayer_models::{
    GoalStatus, PtyAgentState, Session, SessionState, Workstream, WorkstreamStatus,
};
use tokio::sync::{Notify, mpsc};

use crate::gitops::{self, CheckoutSafety};
use crate::pr::{PrState, PrStatus};
use crate::process::binaries::BinaryKind;
use crate::store::PendingMergeArchive;
use crate::worktree;

use super::HyprlayerRuntime;
use super::pr_watcher::Tracked;
use super::sessions::goal_loop::is_idle;
use super::shutdown::TrackedTask;

const MAX_FAILURES: u32 = 5;
const RETRY_BACKOFFS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(120),
];
const PENDING_BUSY_RECHECK: Duration = Duration::from_secs(15);
const DEFERRED_RECHECK: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct ArchiveRunners {
    live: Mutex<HashMap<String, RunningArchive>>,
    generations: AtomicU64,
    stopping: AtomicBool,
}

struct RunningArchive {
    generation: u64,
    task: TrackedTask,
}

struct Registration {
    runners: Arc<ArchiveRunners>,
    workstream_id: String,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut live = self.runners.lock();
        if live
            .get(&self.workstream_id)
            .is_some_and(|r| r.generation == self.generation)
        {
            live.remove(&self.workstream_id);
        }
    }
}

impl ArchiveRunners {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, RunningArchive>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_running(&self, workstream_id: &str) -> bool {
        self.lock().contains_key(workstream_id)
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn take_all(&self) -> Vec<TrackedTask> {
        let mut live = self.lock();
        self.stopping.store(true, Ordering::Release);
        live.drain().map(|(_, r)| r.task).collect()
    }

    fn spawn(
        self: &Arc<Self>,
        workstream_id: String,
        f: impl FnOnce(Arc<Notify>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    ) -> bool {
        let mut live = self.lock();
        if self.stopping.load(Ordering::Acquire) || live.contains_key(&workstream_id) {
            return false;
        }
        let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        let registration = Registration {
            runners: self.clone(),
            workstream_id: workstream_id.clone(),
            generation,
        };
        let task = TrackedTask::spawn(|stop| {
            let fut = f(stop);
            async move {
                let _registration = registration;
                fut.await;
            }
        });
        live.insert(workstream_id, RunningArchive { generation, task });
        true
    }
}

pub(crate) enum AutoArchiveOutcome {
    Archived,
    Deferred,
    Ineligible,
    Stopped,
    Failed(String),
}

pub(crate) struct ArchiveTaskDone {
    run_id: u64,
    setting_epoch: u64,
    workstream_id: String,
    pending: PendingMergeArchive,
    outcome: AutoArchiveOutcome,
}

struct DoneGuard {
    done_tx: Option<mpsc::UnboundedSender<ArchiveTaskDone>>,
    run_id: u64,
    setting_epoch: u64,
    workstream_id: String,
    pending: PendingMergeArchive,
}

impl DoneGuard {
    fn new(
        done_tx: mpsc::UnboundedSender<ArchiveTaskDone>,
        run_id: u64,
        setting_epoch: u64,
        workstream_id: String,
        pending: PendingMergeArchive,
    ) -> Self {
        Self {
            done_tx: Some(done_tx),
            run_id,
            setting_epoch,
            workstream_id,
            pending,
        }
    }

    fn send(mut self, outcome: AutoArchiveOutcome) {
        if let Some(tx) = self.done_tx.take() {
            let _ = tx.send(ArchiveTaskDone {
                run_id: self.run_id,
                setting_epoch: self.setting_epoch,
                workstream_id: self.workstream_id.clone(),
                pending: self.pending.clone(),
                outcome,
            });
        }
    }
}

impl Drop for DoneGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.done_tx.take() {
            let outcome = if std::thread::panicking() {
                AutoArchiveOutcome::Failed("archive task panicked".into())
            } else {
                AutoArchiveOutcome::Stopped
            };
            let _ = tx.send(ArchiveTaskDone {
                run_id: self.run_id,
                setting_epoch: self.setting_epoch,
                workstream_id: self.workstream_id.clone(),
                pending: self.pending.clone(),
                outcome,
            });
        }
    }
}

pub(crate) struct MergeArchiver {
    was_enabled: Option<bool>,
    setting_epoch: u64,
    next_run_id: u64,
    in_flight: HashMap<String, u64>,
    saw_not_merged: HashSet<String>,
    backoff_until: HashMap<String, Instant>,
    has_pending: bool,
    busy_recheck_at: Option<Instant>,
    done_tx: mpsc::UnboundedSender<ArchiveTaskDone>,
    done_rx: mpsc::UnboundedReceiver<ArchiveTaskDone>,
}

impl Default for MergeArchiver {
    fn default() -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Self {
            was_enabled: None,
            setting_epoch: 0,
            next_run_id: 0,
            in_flight: HashMap::new(),
            saw_not_merged: HashSet::new(),
            backoff_until: HashMap::new(),
            has_pending: true,
            busy_recheck_at: None,
            done_tx,
            done_rx,
        }
    }
}

impl MergeArchiver {
    pub(crate) fn enabled(&self) -> bool {
        self.was_enabled == Some(true)
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.has_pending
    }

    pub(crate) fn note_wake(&mut self) {
        self.has_pending = true;
    }

    pub(crate) async fn recv_done(&mut self) -> Option<ArchiveTaskDone> {
        self.done_rx.recv().await
    }

    pub(crate) fn next_wake(&self) -> Option<Instant> {
        let backoff = self.backoff_until.values().copied().min();
        match (self.busy_recheck_at, backoff) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(crate) async fn sync_setting(
        &mut self,
        rt: &HyprlayerRuntime,
        tracked: &HashMap<String, Tracked>,
    ) {
        let enabled = rt.settings.get().await.git.archive_on_merge;
        match (self.was_enabled, enabled) {
            (Some(false), true) => {
                self.saw_not_merged.extend(
                    tracked
                        .iter()
                        .filter(|(_, t)| !t.is_merged())
                        .map(|(id, _)| id.clone()),
                );
                self.backoff_until.clear();
            }
            (None | Some(true), false) => {
                self.setting_epoch = self.setting_epoch.wrapping_add(1);
                self.saw_not_merged.clear();
                self.backoff_until.clear();
                self.has_pending = false;
                self.busy_recheck_at = None;
                let db = rt.db.clone();
                let _ =
                    tokio::task::spawn_blocking(move || db.clear_all_archive_on_merge_pending())
                        .await;
            }
            _ => {}
        }
        self.was_enabled = Some(enabled);
    }

    pub(crate) fn note_not_merged(&mut self, id: &str) {
        if self.was_enabled == Some(true) {
            self.saw_not_merged.insert(id.to_string());
        }
    }

    pub(crate) fn saw_not_merged(&self, id: &str) -> bool {
        self.saw_not_merged.contains(id)
    }

    pub(crate) async fn pending_for_poll(
        &mut self,
        rt: &HyprlayerRuntime,
        item: &Workstream,
        pr_ref: &str,
        status: &PrStatus,
        was_merged: bool,
    ) -> Option<PendingMergeArchive> {
        let observed_live = self.saw_not_merged.remove(&item.id);
        pending_for_observed_merge(rt, item, pr_ref, status, was_merged, observed_live).await
    }

    pub(crate) async fn on_task_done(&mut self, rt: &HyprlayerRuntime, done: ArchiveTaskDone) {
        let ArchiveTaskDone {
            run_id,
            setting_epoch,
            workstream_id,
            mut pending,
            outcome,
        } = done;
        if self.in_flight.get(&workstream_id) == Some(&run_id) {
            self.in_flight.remove(&workstream_id);
        }
        let enabled = rt.settings.get().await.git.archive_on_merge;
        if self.was_enabled != Some(true) || setting_epoch != self.setting_epoch || !enabled {
            self.backoff_until.remove(&workstream_id);
            if enabled {
                self.has_pending = true;
            }
            return;
        }
        match outcome {
            AutoArchiveOutcome::Archived => {
                self.backoff_until.remove(&workstream_id);
            }
            AutoArchiveOutcome::Ineligible => {
                self.backoff_until.remove(&workstream_id);
                if pending_still_matches(rt, &workstream_id, &pending).await {
                    clear_pending(rt, &workstream_id).await;
                }
            }
            AutoArchiveOutcome::Deferred => {
                self.backoff_until.remove(&workstream_id);
                self.has_pending = true;
                self.busy_recheck_at = Some(Instant::now() + DEFERRED_RECHECK);
            }
            AutoArchiveOutcome::Stopped => {
                self.backoff_until.remove(&workstream_id);
                self.has_pending = true;
            }
            AutoArchiveOutcome::Failed(reason) => {
                if !pending_still_matches(rt, &workstream_id, &pending).await {
                    self.backoff_until.remove(&workstream_id);
                    return;
                }
                pending.failures = pending.failures.saturating_add(1);
                tracing::warn!(
                    "archive on merge: archiving {workstream_id} after PR #{} merged failed (attempt {}/{MAX_FAILURES}): {reason}",
                    pending.number,
                    pending.failures
                );
                if pending.failures >= MAX_FAILURES {
                    tracing::warn!(
                        "archive on merge: giving up on {workstream_id} after {MAX_FAILURES} failed attempts"
                    );
                    self.backoff_until.remove(&workstream_id);
                    clear_pending(rt, &workstream_id).await;
                } else {
                    set_pending(rt, &workstream_id, &pending).await;
                    let wait = retry_backoff(pending.failures);
                    self.backoff_until
                        .insert(workstream_id, Instant::now() + wait);
                    self.has_pending = true;
                }
            }
        }
    }

    pub(crate) async fn schedule_pending(&mut self, rt: &Arc<HyprlayerRuntime>) {
        if rt.archive_runners.is_stopping() {
            return;
        }
        if !rt.settings.get().await.git.archive_on_merge {
            self.has_pending = false;
            self.busy_recheck_at = None;
            self.backoff_until.clear();
            return;
        }
        let db = rt.db.clone();
        let rows =
            match tokio::task::spawn_blocking(move || db.list_archive_on_merge_pending()).await {
                Ok(Ok(rows)) => rows,
                Ok(Err(e)) => {
                    tracing::warn!("archive on merge: reading pending workstreams failed: {e}");
                    return;
                }
                Err(e) => {
                    tracing::warn!("archive on merge: read task join error: {e}");
                    return;
                }
            };
        let now = Instant::now();
        let alive: HashSet<&str> = rows.iter().map(|(w, _)| w.id.as_str()).collect();
        self.backoff_until
            .retain(|id, _| alive.contains(id.as_str()));

        let mut still_pending = false;
        let mut any_busy = false;
        for (item, pending) in rows {
            if pending.failures >= MAX_FAILURES {
                clear_pending(rt, &item.id).await;
                continue;
            }
            if self.in_flight.contains_key(&item.id) || rt.archive_runners.is_running(&item.id) {
                still_pending = true;
                continue;
            }
            if let Some(&until) = self.backoff_until.get(&item.id) {
                if now < until {
                    still_pending = true;
                    continue;
                }
                self.backoff_until.remove(&item.id);
            }
            if !eligible_workstream(rt, &item).await {
                clear_pending(rt, &item.id).await;
                continue;
            }
            if workstream_busy(rt, &item.id).await {
                still_pending = true;
                any_busy = true;
                continue;
            }
            still_pending = true;
            let rt_task = rt.clone();
            let done_tx = self.done_tx.clone();
            let workstream_id = item.id.clone();
            let tracked_id = workstream_id.clone();
            let run_id = self.next_run_id.wrapping_add(1);
            let setting_epoch = self.setting_epoch;
            let spawned = rt
                .archive_runners
                .spawn(workstream_id.clone(), move |stop| {
                    let guard =
                        DoneGuard::new(done_tx, run_id, setting_epoch, workstream_id, pending);
                    Box::pin(async move {
                        let outcome = run_archive_task(&rt_task, &item, &guard.pending, stop).await;
                        guard.send(outcome);
                    })
                });
            if spawned {
                self.next_run_id = run_id;
                self.in_flight.insert(tracked_id, run_id);
            }
        }
        self.has_pending = still_pending;
        self.busy_recheck_at = any_busy.then(|| now + PENDING_BUSY_RECHECK);
    }
}

async fn run_archive_task(
    rt: &HyprlayerRuntime,
    item: &Workstream,
    pending: &PendingMergeArchive,
    stop: Arc<Notify>,
) -> AutoArchiveOutcome {
    if rt.coordinator.is_stopped() {
        return AutoArchiveOutcome::Stopped;
    }
    match check_checkout_local(item, pending).await {
        CheckoutSafety::Safe => {}
        CheckoutSafety::Unsafe => {
            tracing::info!(
                "archive on merge: leaving {} active (uncommitted changes, non-clean git state, detached HEAD, or commits outside PR #{})",
                item.id,
                pending.number
            );
            return AutoArchiveOutcome::Ineligible;
        }
        CheckoutSafety::MissingPrHead => {
            let fetched = fetch_pr_head_once(rt, item, pending, &stop).await;
            if !fetched {
                return AutoArchiveOutcome::Stopped;
            }
            if check_checkout_local(item, pending).await != CheckoutSafety::Safe {
                tracing::info!(
                    "archive on merge: leaving {} active (PR #{} head not in local repo or checkout not contained in it)",
                    item.id,
                    pending.number
                );
                return AutoArchiveOutcome::Ineligible;
            }
        }
    }
    rt.workstreams().archive_auto(&item.id, pending, stop).await
}

async fn fetch_pr_head_once(
    rt: &HyprlayerRuntime,
    item: &Workstream,
    pending: &PendingMergeArchive,
    stop: &Notify,
) -> bool {
    let Ok(git) = rt.binaries.require(BinaryKind::Git).await else {
        return true;
    };
    let overlay = rt.child_env().await;
    let worktree = Path::new(&item.worktree_path);
    let fetch = worktree::fetch_pr_head_unattended(
        &git,
        worktree,
        Some(&item.base_branch),
        pending.number,
        &pending.head_ref_oid,
        &overlay,
    );
    tokio::select! {
        res = fetch => {
            if let Err(e) = res {
                tracing::debug!(
                    "archive on merge: fetching PR #{} head for {} failed: {e}",
                    pending.number,
                    item.id
                );
            }
            true
        }
        _ = stop.notified() => false,
    }
}

pub(crate) async fn pending_for_observed_merge(
    rt: &HyprlayerRuntime,
    item: &Workstream,
    pr_ref: &str,
    status: &PrStatus,
    was_merged: bool,
    observed_live: bool,
) -> Option<PendingMergeArchive> {
    if status.state != PrState::Merged || was_merged || !eligible_static(item) {
        return None;
    }
    let git = rt.settings.get().await.git;
    if !git.archive_on_merge || !merge_counts(status, git.archive_on_merge_since, observed_live) {
        return None;
    }
    Some(PendingMergeArchive {
        pr_ref: pr_ref.to_string(),
        number: status.number,
        head_ref_oid: status.head_ref_oid.clone(),
        failures: 0,
    })
}

pub(crate) fn eligible_static(item: &Workstream) -> bool {
    item.status == WorkstreamStatus::Active && item.app_owns_worktree() && !item.lead
}

fn merge_counts(status: &PrStatus, since: Option<f64>, observed_live: bool) -> bool {
    match status.merged_at {
        Some(merged_at) => since.is_none_or(|enabled_at| merged_at >= enabled_at),
        None => observed_live,
    }
}

fn retry_backoff(failures: u32) -> Duration {
    let idx = (failures.saturating_sub(1) as usize).min(RETRY_BACKOFFS.len() - 1);
    RETRY_BACKOFFS[idx]
}

async fn eligible_workstream(rt: &HyprlayerRuntime, item: &Workstream) -> bool {
    if !eligible_static(item) {
        return false;
    }
    let db = rt.db.clone();
    let id = item.id.clone();
    match tokio::task::spawn_blocking(move || db.list_sessions(&id)).await {
        Ok(Ok(sessions)) => !sessions.iter().any(|s| s.lead),
        _ => false,
    }
}

async fn workstream_busy(rt: &HyprlayerRuntime, id: &str) -> bool {
    let (db, wid) = (rt.db.clone(), id.to_string());
    let Ok(Ok(sessions)) = tokio::task::spawn_blocking(move || db.list_sessions(&wid)).await else {
        return true;
    };
    workstream_busy_for_sessions(rt, id, &sessions).await
}

pub(crate) async fn workstream_busy_for_sessions(
    rt: &HyprlayerRuntime,
    id: &str,
    sessions: &[Session],
) -> bool {
    let pty_agents = rt.pty_agents.list(Some(id));
    if pty_agents
        .iter()
        .any(|a| !matches!(a.state, PtyAgentState::Idle | PtyAgentState::Exited))
    {
        return true;
    }
    let pty_agent_ids: HashSet<&str> = pty_agents.iter().map(|a| a.terminal_id.as_str()).collect();
    for (terminal_id, terminal) in rt.terminals.for_workstream(id).await {
        if !pty_agent_ids.contains(terminal_id.as_str()) && terminal.has_foreground_command() {
            return true;
        }
    }
    let (db, wid) = (rt.db.clone(), id.to_string());
    let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let (goals_running, any_held) = match tokio::task::spawn_blocking(move || {
        let goals = db.list_goals(Some(&wid), true)?;
        let running = goals.iter().any(|g| g.status == GoalStatus::Running);
        let mut held = false;
        for sid in &session_ids {
            if !db.held_messages(sid)?.is_empty() {
                held = true;
                break;
            }
        }
        Ok::<_, crate::error::CoreError>((running, held))
    })
    .await
    {
        Ok(Ok(pair)) => pair,
        _ => return true,
    };
    if goals_running || any_held {
        return true;
    }
    let sessions_svc = rt.sessions();
    for session in sessions {
        if session.working
            || matches!(
                session.state,
                SessionState::Starting
                    | SessionState::AwaitingPermission
                    | SessionState::AwaitingQuestion
            )
        {
            return true;
        }
        let Some(driver) = sessions_svc.live_driver(&session.id).await else {
            continue;
        };
        if rt
            .session_actors
            .settle_arrivals(&session.id)
            .await
            .is_err()
        {
            return true;
        }
        let driver_busy = !driver.waiting().is_empty()
            || !driver.unread_on_show().is_empty()
            || !driver.open_prompts().is_empty()
            || driver
                .pending_requests()
                .is_some_and(|pending| !pending.is_empty());
        if driver_busy
            || !is_idle(&rt.session_actors, &session.id).await
            || sessions_svc
                .background_pending(&session.id)
                .await
                .unwrap_or(true)
        {
            return true;
        }
    }
    false
}

pub(crate) async fn check_checkout_local(
    item: &Workstream,
    pending: &PendingMergeArchive,
) -> CheckoutSafety {
    let worktree = item.worktree_path.clone();
    let expected_branch = item.pr_number.is_none().then(|| pending.pr_ref.clone());
    let head_oid = pending.head_ref_oid.clone();
    tokio::task::spawn_blocking(move || {
        gitops::check_checkout_merged(Path::new(&worktree), expected_branch.as_deref(), &head_oid)
    })
    .await
    .unwrap_or(CheckoutSafety::Unsafe)
}

async fn pending_still_matches(
    rt: &HyprlayerRuntime,
    id: &str,
    expected: &PendingMergeArchive,
) -> bool {
    let db = rt.db.clone();
    let wid = id.to_string();
    let pr_ref = expected.pr_ref.clone();
    let number = expected.number;
    let head_ref_oid = expected.head_ref_oid.clone();
    tokio::task::spawn_blocking(move || db.list_archive_on_merge_pending())
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|rows| {
            rows.into_iter().any(|(w, p)| {
                w.id == wid
                    && p.pr_ref == pr_ref
                    && p.number == number
                    && p.head_ref_oid == head_ref_oid
            })
        })
}

async fn set_pending(rt: &HyprlayerRuntime, id: &str, pending: &PendingMergeArchive) {
    let (db, wid, pending) = (rt.db.clone(), id.to_string(), pending.clone());
    if let Ok(Err(e)) =
        tokio::task::spawn_blocking(move || db.set_archive_on_merge_pending(&wid, Some(&pending)))
            .await
    {
        tracing::warn!("archive on merge: saving pending state for {id} failed: {e}");
    }
}

async fn clear_pending(rt: &HyprlayerRuntime, id: &str) {
    let (db, wid) = (rt.db.clone(), id.to_string());
    if let Ok(Err(e)) =
        tokio::task::spawn_blocking(move || db.set_archive_on_merge_pending(&wid, None)).await
    {
        tracing::warn!("archive on merge: clearing pending state for {id} failed: {e}");
    }
}
