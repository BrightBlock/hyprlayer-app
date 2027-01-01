use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};

use crate::config::ConfigService;
use crate::error::CoreError;
use crate::gitops;
use crate::index::watcher::WatchHandle;
use crate::pr::{self, PrLookup, PrLookupFailure, PrState, PrStatus, Quota};
use crate::process::binaries::{BinaryKind, BinaryResolver};
use crate::store::{Db, LinkedPr, ObservedPr, PrObservation, PrRecorded, Workstream, now_ms};
use hyprlayer_models::RuntimeEvent;

use super::HyprlayerRuntime;
use super::archive_on_merge::MergeArchiver;
use super::doc_status;
use super::shutdown::TrackedTask;
use super::workstreams::{current_pr_ref, has_own_pr, pr_dir, workstream_pr};

const FAST: Duration = Duration::from_secs(8);
const MEDIUM: Duration = Duration::from_secs(20);
const SLOW: Duration = Duration::from_secs(60);

const BG_OPEN: Duration = Duration::from_secs(5 * 60);
const BG_IDLE: Duration = Duration::from_secs(20 * 60);

const RATE_LIMITED: Duration = Duration::from_secs(15 * 60);

const MIN_TICK: Duration = Duration::from_secs(4);

const MAX_CONCURRENT: usize = 6;

const RECORD_SWEEP: Duration = BG_IDLE;
const RECORDS_PER_SWEEP: usize = 12;

const QUOTA_FLOOR: u32 = 50;

// Reported on the change, not every tick.
static GH_MISSING_REPORTED: AtomicBool = AtomicBool::new(false);
static SIGNED_OUT_REPORTED: AtomicBool = AtomicBool::new(false);

/// Every workstream a client watches; `None` where there was nothing to watch.
pub type WorktreeWatch = Arc<AsyncMutex<HashMap<String, Option<WatchHandle>>>>;

pub(crate) struct PrEntry {
    pub(crate) pr_ref: String,
    pub(crate) lookup: PrLookup,
    asked: Instant,
}

pub(crate) type PrCache = Arc<RwLock<HashMap<String, PrEntry>>>;

pub(crate) fn cached_lookup(cache: &PrCache, id: &str, pr_ref: &str) -> Option<PrLookup> {
    let cache = cache.read().unwrap_or_else(PoisonError::into_inner);
    cache
        .get(id)
        .filter(|e| e.pr_ref == pr_ref)
        .map(|e| e.lookup.clone())
}

pub(crate) fn cached_lookup_any_ref(cache: &PrCache, id: &str) -> Option<(String, PrLookup)> {
    let cache = cache.read().unwrap_or_else(PoisonError::into_inner);
    cache.get(id).map(|e| (e.pr_ref.clone(), e.lookup.clone()))
}

pub(crate) fn cached_age(cache: &PrCache, id: &str) -> Option<Duration> {
    let cache = cache.read().unwrap_or_else(PoisonError::into_inner);
    cache.get(id).map(|e| e.asked.elapsed())
}

pub(crate) fn edit_cached_pr(cache: &PrCache, id: &str, edit: impl FnOnce(&mut PrStatus)) {
    let mut cache = cache.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(PrLookup::Found { pr } | PrLookup::Failed { last: Some(pr), .. }) =
        cache.get_mut(id).map(|e| &mut e.lookup)
    {
        edit(pr);
    }
}

pub(crate) fn record_while_cached(
    db: &Db,
    cache: &PrCache,
    id: &str,
    shown: Option<&PrStatus>,
    seen: &PrObservation,
) -> Result<Option<PrRecorded>, CoreError> {
    db.record_pr_observation(id, seen, |row| {
        let cached = cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .is_none_or(|e| {
                e.pr_ref == seen.pr_ref
                    && e.lookup.known().map(PrStatus::observed) == shown.map(PrStatus::observed)
            });
        cached && current_pr_ref(row).as_deref() == Some(&seen.pr_ref)
    })
}

pub(crate) fn follow_pr(
    db: &Db,
    cache: &PrCache,
    id: &str,
    pr: Option<&PrStatus>,
) -> Result<(), CoreError> {
    let linked = pr.map(|pr| LinkedPr {
        observed: pr.observed(),
        head: pr.head_ref_oid.clone(),
    });
    db.follow_pr(id, linked.as_ref(), || match pr {
        Some(pr) => insert_lookup(
            cache,
            id,
            pr.number.to_string(),
            PrLookup::Found { pr: pr.clone() },
        ),
        None => forget_lookup(cache, id),
    })
}

// WHY: with no entry at all, a lookup already on its way would be stored again.
pub(crate) fn forget_lookup(cache: &PrCache, id: &str) {
    insert_lookup(cache, id, String::new(), PrLookup::Unknown);
}

fn insert_lookup(cache: &PrCache, id: &str, pr_ref: String, lookup: PrLookup) {
    cache
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            id.to_string(),
            PrEntry {
                pr_ref,
                lookup,
                asked: Instant::now(),
            },
        );
}

pub(crate) fn store_lookup(
    cache: &PrCache,
    id: &str,
    pr_ref: &str,
    next: PrLookup,
    keep_last: bool,
    asked: Instant,
) -> Option<(PrLookup, bool)> {
    let mut cache = cache.write().unwrap_or_else(PoisonError::into_inner);
    if cache.get(id).is_some_and(|e| asked < e.asked) {
        return None;
    }
    let same_ref = cache.get(id).filter(|e| e.pr_ref == pr_ref);
    let next = match next {
        PrLookup::Failed { cause, last } if keep_last => PrLookup::Failed {
            cause,
            last: same_ref.and_then(|e| e.lookup.known().cloned()).or(last),
        },
        next => next,
    };
    let changed = same_ref.is_none_or(|e| e.lookup != next);
    cache.insert(
        id.to_string(),
        PrEntry {
            pr_ref: pr_ref.to_string(),
            lookup: next.clone(),
            asked,
        },
    );
    Some((next, changed))
}

pub(crate) fn store_merged_if_matching(
    cache: &PrCache,
    id: &str,
    pr_ref: &str,
    status: PrStatus,
    fallback_pr: Option<u32>,
    still_on_branch: impl FnOnce() -> bool,
) -> Option<bool> {
    let mut cache = cache.write().unwrap_or_else(PoisonError::into_inner);
    let saved_matches = match cache.get(id) {
        Some(e) if e.pr_ref == pr_ref => {
            e.lookup.known().is_some_and(|p| p.number == status.number)
        }
        Some(_) => false,
        None => fallback_pr == Some(status.number),
    };
    if !saved_matches || !still_on_branch() {
        return None;
    }
    let next = PrLookup::Found { pr: status };
    let changed = cache
        .get(id)
        .filter(|e| e.pr_ref == pr_ref)
        .is_none_or(|e| e.lookup != next);
    cache.insert(
        id.to_string(),
        PrEntry {
            pr_ref: pr_ref.to_string(),
            lookup: next,
            asked: Instant::now(),
        },
    );
    Some(changed)
}

#[derive(Default)]
pub(crate) struct PrBudget(std::sync::Mutex<Budget>);

#[derive(Default)]
struct Budget {
    quota: Option<Quota>,
    watcher_backoff_until: Option<f64>,
}

impl PrBudget {
    fn lock(&self) -> std::sync::MutexGuard<'_, Budget> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn record(&self, quota: Quota) {
        self.lock().quota = Some(quota);
    }

    fn quota_spent(&self, now: f64) {
        let mut budget = self.lock();
        let reset_at = budget
            .quota
            .and_then(|q| q.reset_at)
            .filter(|&reset| reset > now)
            .unwrap_or(now + RATE_LIMITED.as_millis() as f64);
        if budget.quota.is_none_or(|q| q.remaining > 0) {
            let wait = Duration::from_millis((reset_at - now) as u64);
            tracing::warn!("pr watch: GitHub API quota spent, holding off {wait:?}");
        }
        budget.quota = Some(Quota {
            limit: budget.quota.map_or(0, |q| q.limit),
            remaining: 0,
            reset_at: Some(reset_at),
        });
    }

    fn secondary_limited(&self, now: f64) {
        let mut budget = self.lock();
        if budget
            .watcher_backoff_until
            .is_none_or(|until| until <= now)
        {
            tracing::warn!(
                "pr watch: GitHub secondary rate limit, polling resumes in {RATE_LIMITED:?}"
            );
        }
        budget.watcher_backoff_until = Some(now + RATE_LIMITED.as_millis() as f64);
    }

    pub(crate) fn held(&self, now: f64, background: bool) -> Option<f64> {
        let quota = self.lock().quota?;
        let reset = quota.reset_at.filter(|&reset| reset > now)?;
        let low = quota.remaining < QUOTA_FLOOR
            || (background && u64::from(quota.remaining) * 10 < u64::from(quota.limit));
        low.then_some(reset)
    }

    fn watcher_backoff(&self, now: f64) -> Option<f64> {
        self.lock()
            .watcher_backoff_until
            .filter(|&until| until > now)
    }
}

fn note_rate_limit(budget: &PrBudget, text: &str) -> Option<PrLookupFailure> {
    let now = now_ms();
    if is_secondary_limit(text) {
        budget.secondary_limited(now);
        Some(PrLookupFailure::Other)
    } else if is_rate_limited(text) {
        budget.quota_spent(now);
        Some(PrLookupFailure::RateLimited {
            resumes_at: budget.held(now, false),
        })
    } else {
        None
    }
}

pub(crate) fn failure_cause(e: &CoreError, budget: &PrBudget) -> PrLookupFailure {
    let text = e.to_string();
    note_rate_limit(budget, &text).unwrap_or_else(|| {
        if crate::repos::is_github_auth_failure(&text) {
            PrLookupFailure::SignedOut
        } else {
            PrLookupFailure::Other
        }
    })
}

#[derive(Default)]
pub(crate) struct PrKick {
    ids: std::sync::Mutex<HashSet<String>>,
    notify: Notify,
}

impl PrKick {
    pub(crate) fn kick(&self, id: &str) {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_string());
        self.notify.notify_one();
    }

    fn take(&self) -> HashSet<String> {
        std::mem::take(&mut *self.ids.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

pub struct PrWatcherContext {
    pub(crate) runtime: Weak<HyprlayerRuntime>,
    pub binaries: Arc<BinaryResolver>,
    pub db: Arc<Db>,
    pub config: Arc<ConfigService>,
    pub worktree_watch: WorktreeWatch,
    pub focused: Arc<AtomicBool>,
    pub focus_changed: Arc<Notify>,
    pub events: broadcast::Sender<RuntimeEvent>,
    pub env_overlay: Arc<RwLock<BTreeMap<String, String>>>,
    pub(crate) pr_cache: PrCache,
    pub(crate) kick: Arc<PrKick>,
    pub(crate) budget: Arc<PrBudget>,
    pub(crate) archive_wake: Arc<Notify>,
}

pub(crate) struct Tracked {
    status: Option<PrStatus>,
    due: Instant,
    pr_ref: String,
    /// A moved-to ref whose lookup failed: it waits out `due` instead of retrying every tick.
    failed_ref: Option<String>,
    settled: Option<Settled>,
}

impl Tracked {
    fn ask_again(&mut self, polled_at: Instant) {
        self.settled = None;
        self.due = polled_at + MIN_TICK;
    }

    pub(crate) fn is_merged(&self) -> bool {
        self.settled
            .as_ref()
            .is_some_and(|s| s.state == PrState::Merged)
            || self
                .status
                .as_ref()
                .is_some_and(|s| s.state == PrState::Merged)
    }
}

struct Settled {
    number: u32,
    state: PrState,
    head: String,
    tip_then: Option<String>,
}

impl Settled {
    fn of(status: &PrStatus, item: &Workstream, pr_ref: &str) -> Option<Self> {
        (status.state != PrState::Open).then(|| Settled {
            number: status.number,
            state: status.state,
            head: status.head_ref_oid.clone(),
            tip_then: gitops::local_tip(pr_dir(item), pr_ref),
        })
    }
}

#[derive(Default)]
struct WatchState {
    tracked: HashMap<String, Tracked>,
    active: HashSet<String>,
    swept_at: Option<Instant>,
    /// Records whose number names no PR in their project's repository.
    unresolved: HashSet<PathBuf>,
}

pub fn spawn(ctx: PrWatcherContext) -> TrackedTask {
    TrackedTask::spawn(async move |stop| {
        let mut state = WatchState::default();
        let mut events = ctx.events.subscribe();
        let mut events_open = true;
        let mut archiver = MergeArchiver::default();
        if let Some(rt) = ctx.runtime.upgrade() {
            archiver.sync_setting(&rt, &state.tracked).await;
            archiver.schedule_pending(&rt).await;
        }
        loop {
            let focused = ctx.focused.load(Ordering::Relaxed);
            if !focused && !archiver.enabled() {
                let wait = archiver
                    .next_wake()
                    .map(|at| at.saturating_duration_since(Instant::now()))
                    .map_or(SLOW, |d| d.min(SLOW));
                tokio::select! {
                    _ = ctx.focus_changed.notified() => {}
                    _ = ctx.kick.notify.notified() => {}
                    _ = ctx.archive_wake.notified() => {
                        archiver.note_wake();
                        if let Some(rt) = ctx.runtime.upgrade() {
                            archiver.sync_setting(&rt, &state.tracked).await;
                            archiver.schedule_pending(&rt).await;
                        }
                    }
                    Some(done) = archiver.recv_done() => {
                        if let Some(rt) = ctx.runtime.upgrade() {
                            archiver.on_task_done(&rt, done).await;
                            archiver.schedule_pending(&rt).await;
                        }
                    }
                    ev = events.recv(), if events_open => {
                        handle_event(ev, &ctx, &state.tracked, &mut archiver, &mut events_open).await;
                    }
                    _ = tokio::time::sleep(wait) => {
                        if archiver.has_pending()
                            && let Some(rt) = ctx.runtime.upgrade()
                        {
                            archiver.schedule_pending(&rt).await;
                        }
                    }
                    _ = stop.notified() => return,
                }
                continue;
            }

            let delay = tick(&ctx, &mut state, &mut archiver, focused).await;
            let wait = archiver
                .next_wake()
                .map(|at| at.saturating_duration_since(Instant::now()))
                .map_or(delay, |d| d.min(delay));
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = ctx.focus_changed.notified() => {}
                _ = ctx.kick.notify.notified() => {}
                _ = ctx.archive_wake.notified() => {
                    archiver.note_wake();
                    if let Some(rt) = ctx.runtime.upgrade() {
                        archiver.sync_setting(&rt, &state.tracked).await;
                        archiver.schedule_pending(&rt).await;
                    }
                }
                Some(done) = archiver.recv_done() => {
                    if let Some(rt) = ctx.runtime.upgrade() {
                        archiver.on_task_done(&rt, done).await;
                        archiver.schedule_pending(&rt).await;
                    }
                }
                ev = events.recv(), if events_open => {
                    handle_event(ev, &ctx, &state.tracked, &mut archiver, &mut events_open).await;
                }
                _ = stop.notified() => return,
            }
        }
    })
}

async fn handle_event(
    event: Result<RuntimeEvent, RecvError>,
    ctx: &PrWatcherContext,
    tracked: &HashMap<String, Tracked>,
    archiver: &mut MergeArchiver,
    events_open: &mut bool,
) {
    match event {
        Ok(RuntimeEvent::SettingsChanged) => {
            if let Some(rt) = ctx.runtime.upgrade() {
                archiver.sync_setting(&rt, tracked).await;
            }
        }
        Ok(
            RuntimeEvent::SessionLifecycle { .. }
            | RuntimeEvent::SessionWorking { working: false, .. }
            | RuntimeEvent::PtyAgentChanged { .. }
            | RuntimeEvent::GoalChanged { .. },
        )
        | Err(RecvError::Lagged(_)) => {
            if archiver.has_pending()
                && let Some(rt) = ctx.runtime.upgrade()
            {
                archiver.schedule_pending(&rt).await;
            }
        }
        Err(RecvError::Closed) => *events_open = false,
        Ok(_) => {}
    }
}

fn settled_from_row(item: &Workstream, now: Instant) -> Option<Tracked> {
    let observed = item.observed_pr.filter(|o| o.state != PrState::Open)?;
    let head = item.observed_pr_head.clone()?;
    if item.is_folder() {
        return None;
    }
    let pr_ref =
        current_pr_ref(item).filter(|r| item.observed_ref.as_deref() == Some(r.as_str()))?;
    let tip_then = item.observed_pr_tip.clone();
    Some(Tracked {
        status: None,
        due: now + SLOW,
        pr_ref,
        failed_ref: None,
        settled: Some(Settled {
            number: observed.number,
            state: observed.state,
            head,
            tip_then,
        }),
    })
}

fn unsettle_if_the_cache_disagrees(t: &mut Tracked, cached: Option<PrLookup>, now: Instant) {
    let Some(s) = &t.settled else { return };
    let disagrees = match cached {
        Some(PrLookup::Failed { .. }) => true,
        Some(PrLookup::Found { pr }) => pr.number != s.number || pr.state != s.state,
        _ => false,
    };
    if disagrees {
        t.settled = None;
        t.due = now;
    }
}

fn mark_open_prs_stale(cache: &PrCache, resumes: f64) -> Vec<String> {
    let mut cache = cache.write().unwrap_or_else(PoisonError::into_inner);
    let mut marked = Vec::new();
    for (id, entry) in cache.iter_mut() {
        let stale = match &entry.lookup {
            PrLookup::Found { pr } if pr.state == PrState::Open => PrLookup::Failed {
                cause: PrLookupFailure::RateLimited {
                    resumes_at: Some(resumes),
                },
                last: Some(pr.clone()),
            },
            _ => continue,
        };
        entry.lookup = stale;
        marked.push(id.clone());
    }
    marked
}

fn until(epoch_ms: f64) -> Duration {
    Duration::from_millis((epoch_ms - now_ms()).max(0.0) as u64)
}

async fn tick(
    ctx: &PrWatcherContext,
    st: &mut WatchState,
    archiver: &mut MergeArchiver,
    focused: bool,
) -> Duration {
    let now = Instant::now();
    if let Some(rt) = ctx.runtime.upgrade() {
        archiver.sync_setting(&rt, &st.tracked).await;
    }

    if let Some(resumes) = hold(ctx) {
        return until(resumes).clamp(MIN_TICK, SLOW);
    }

    let Ok(gh) = ctx.binaries.require(BinaryKind::Gh).await else {
        if !GH_MISSING_REPORTED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "pr watch: gh was not found; PR status stays unknown until it is installed"
            );
        }
        return SLOW;
    };
    GH_MISSING_REPORTED.store(false, Ordering::Relaxed);

    let db = ctx.db.clone();
    let items = match tokio::task::spawn_blocking(move || db.list_active_workstreams()).await {
        Ok(Ok(items)) => items,
        Ok(Err(e)) => {
            tracing::warn!("pr watch: listing workstreams failed: {e}");
            return SLOW;
        }
        Err(e) => {
            tracing::warn!("pr watch: list task join error: {e}");
            return SLOW;
        }
    };

    let active: HashSet<String> = if focused {
        ctx.worktree_watch.lock().await.keys().cloned().collect()
    } else {
        HashSet::new()
    };

    let alive: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    st.tracked.retain(|id, _| alive.contains(id.as_str()));
    ctx.pr_cache
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|id, _| alive.contains(id.as_str()));

    for id in active.difference(&st.active) {
        if let Some(t) = st.tracked.get_mut(id) {
            t.due = now;
        }
    }
    st.active.clone_from(&active);
    let kicked = ctx.kick.take();

    let projects: HashMap<String, String> = items
        .iter()
        .filter(|item| has_own_pr(item))
        .map(|item| (item.id.clone(), item.project_path.clone()))
        .collect();

    for item in &items {
        if !st.tracked.contains_key(&item.id)
            && let Some(t) = settled_from_row(item, now)
        {
            st.tracked.insert(item.id.clone(), t);
        }
    }
    for (id, t) in st.tracked.iter_mut() {
        unsettle_if_the_cache_disagrees(t, cached_lookup(&ctx.pr_cache, id, &t.pr_ref), now);
    }

    // A merged PR is never polled again, but its record can land after the merge.
    let resettle: Vec<(String, u32)> = st
        .tracked
        .iter()
        .filter_map(|(id, t)| match &t.settled {
            Some(s) if s.state == PrState::Merged => Some((id.clone(), s.number)),
            _ => None,
        })
        .collect();
    for (id, number) in resettle {
        if let Some(project) = projects.get(&id) {
            doc_status::settle_merged_record(ctx.db.clone(), &ctx.config, &id, project, number)
                .await;
        }
    }

    let to_poll: Vec<(Workstream, String)> = items
        .into_iter()
        .filter(|item| !item.is_folder())
        .filter_map(|item| {
            let pr_ref = current_pr_ref(&item)?;
            let kicked = kicked.contains(&item.id);
            let not_github = matches!(
                cached_lookup(&ctx.pr_cache, &item.id, &pr_ref),
                Some(PrLookup::NotGitHub)
            );
            if not_github && !kicked {
                return None;
            }
            let work_past = |s: &Settled| {
                item.pr_number.is_none()
                    && gitops::has_work_past(pr_dir(&item), &pr_ref, &s.head, s.tip_then.as_deref())
            };
            let due = is_due(st.tracked.get(&item.id), &pr_ref, now, kicked, work_past);
            let held = ctx
                .budget
                .held(now_ms(), !active.contains(&item.id))
                .is_some();
            (due && !held).then_some((item, pr_ref))
        })
        .collect();

    let overlay: Vec<(String, String)> = ctx
        .env_overlay
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let overlay = ctx.binaries.child_env(overlay).await;
    let results = poll_all(&gh, to_poll, &overlay, &ctx.budget, &active).await;
    let polled_at = Instant::now();

    for (item, pr_ref, lookup) in results {
        let id = item.id.clone();
        let moved = item
            .observed_ref
            .as_deref()
            .is_some_and(|seen| seen != pr_ref);
        let Some((_, entry_changed)) =
            store_lookup(&ctx.pr_cache, &id, &pr_ref, lookup.clone(), !moved, now)
        else {
            if let Some(t) = st.tracked.get_mut(&id) {
                t.ask_again(polled_at);
            }
            continue;
        };
        let status = match lookup {
            PrLookup::Found { pr } => Some(pr),
            PrLookup::NoPr | PrLookup::NotGitHub | PrLookup::Unknown => None,
            PrLookup::Failed { cause, .. } => {
                let rate_limited = matches!(cause, PrLookupFailure::RateLimited { .. });
                if cause == PrLookupFailure::SignedOut
                    && !SIGNED_OUT_REPORTED.swap(true, Ordering::Relaxed)
                {
                    tracing::warn!("pr watch: gh is not signed in; run `gh auth login`");
                }
                let is_active = active.contains(&id);
                let usual = st.tracked.get(&id).map(|t| cadence(&t.status, is_active));
                let wait = retry_wait(&cause, moved, usual);
                let t = st.tracked.entry(id.clone()).or_insert(Tracked {
                    status: None,
                    due: polled_at,
                    pr_ref: item.observed_ref.clone().unwrap_or_else(|| pr_ref.clone()),
                    failed_ref: None,
                    settled: None,
                });
                if !rate_limited {
                    t.due = polled_at + wait;
                }
                t.settled = None;
                if !moved && t.pr_ref != pr_ref {
                    t.status = None;
                    t.pr_ref.clone_from(&pr_ref);
                }
                // Lists stop showing the old ref's PR now, not once a lookup succeeds.
                if moved && t.failed_ref.as_deref() != Some(pr_ref.as_str()) {
                    t.failed_ref = Some(pr_ref);
                    let _ = ctx.events.send(RuntimeEvent::PrStatusChanged {
                        workstream_id: id,
                        observed_pr_changed: true,
                    });
                } else if entry_changed {
                    let _ = ctx.events.send(RuntimeEvent::PrStatusChanged {
                        workstream_id: id,
                        observed_pr_changed: false,
                    });
                }
                continue;
            }
        };
        if SIGNED_OUT_REPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!("pr watch: gh is signed in again");
        }
        let changed = st.tracked.get(&id).map(|t| &t.status) != Some(&status);
        let settled = status.as_ref().and_then(|s| Settled::of(s, &item, &pr_ref));
        let own = status.as_ref().filter(|_| projects.contains_key(&id));
        let observed = own.map(PrStatus::observed);
        let head = own.map(|s| s.head_ref_oid.clone());
        let tip = own.and(settled.as_ref()).and_then(|s| s.tip_then.clone());
        let merged_status = status
            .as_ref()
            .filter(|s| s.state == PrState::Merged)
            .cloned();
        let observed_live = archiver.saw_not_merged(&id);
        let pending_archive = match &merged_status {
            Some(s) => match ctx.runtime.upgrade() {
                Some(rt) => archiver.pending_for_poll(&rt, &item, &pr_ref, s).await,
                None => None,
            },
            None => {
                archiver.note_not_merged(&id);
                None
            }
        };
        let recorded = record_observed(
            ctx,
            &id,
            status.clone(),
            PrObservation {
                pr_ref: pr_ref.clone(),
                observed,
                head,
                tip,
                pending_archive,
            },
        )
        .await;
        let Some(PrRecorded {
            changed: recorded,
            queued_archive,
        }) = recorded
        else {
            if observed_live {
                archiver.note_not_merged(&id);
            }
            if let Some(t) = st.tracked.get_mut(&id) {
                t.ask_again(polled_at);
            }
            if entry_changed {
                let _ = ctx.events.send(RuntimeEvent::PrStatusChanged {
                    workstream_id: id,
                    observed_pr_changed: false,
                });
            }
            continue;
        };
        if let Some(s) = status.as_ref().filter(|s| s.state != PrState::Open)
            && let Some(project) = projects
                .get(&id)
                .filter(|_| settles_again(&item, &pr_ref, s))
        {
            doc_status::settle_workstream(
                ctx.db.clone(),
                &ctx.config,
                &id,
                project,
                s.number,
                s.state,
            )
            .await;
        }
        if queued_archive {
            archiver.note_wake();
        }
        let due = polled_at + cadence(&status, active.contains(&id));
        st.tracked.insert(
            id.clone(),
            Tracked {
                status,
                due,
                pr_ref,
                failed_ref: None,
                settled,
            },
        );
        if changed || recorded || entry_changed {
            let _ = ctx.events.send(RuntimeEvent::PrStatusChanged {
                workstream_id: id.clone(),
                observed_pr_changed: recorded,
            });
        }
    }

    if let Some(rt) = ctx.runtime.upgrade() {
        archiver.schedule_pending(&rt).await;
    }

    let sweep_due = st
        .swept_at
        .is_none_or(|at| polled_at.saturating_duration_since(at) >= RECORD_SWEEP);
    if sweep_due && ctx.budget.held(now_ms(), true).is_none() {
        st.swept_at = Some(polled_at);
        let tracked: HashSet<(String, u32)> = st
            .tracked
            .iter()
            .filter_map(|(id, t)| {
                let number = t
                    .status
                    .as_ref()
                    .map(|s| s.number)
                    .or(t.settled.as_ref().map(|s| s.number))?;
                Some((projects.get(id)?.clone(), number))
            })
            .collect();
        sweep_records(ctx, &gh, &overlay, &tracked, &mut st.unresolved).await;
    }

    let held_until = hold(ctx).map(|resumes| polled_at + until(resumes));
    next_tick(&st.tracked, polled_at, held_until)
}

fn hold(ctx: &PrWatcherContext) -> Option<f64> {
    let Some(resumes) = ctx.budget.held(now_ms(), false) else {
        return ctx.budget.watcher_backoff(now_ms());
    };
    for id in mark_open_prs_stale(&ctx.pr_cache, resumes) {
        let _ = ctx.events.send(RuntimeEvent::PrStatusChanged {
            workstream_id: id,
            observed_pr_changed: false,
        });
    }
    Some(resumes)
}

fn is_due(
    t: Option<&Tracked>,
    pr_ref: &str,
    now: Instant,
    kicked: bool,
    work_past: impl FnOnce(&Settled) -> bool,
) -> bool {
    let Some(t) = t else { return true };
    if t.pr_ref != pr_ref && t.failed_ref.as_deref() != Some(pr_ref) {
        return true;
    }
    let settled = t.pr_ref == pr_ref && t.settled.as_ref().is_some_and(|s| !work_past(s));
    kicked || (!settled && t.due <= now)
}

fn settles_again(row_at_tick_start: &Workstream, pr_ref: &str, s: &PrStatus) -> bool {
    row_at_tick_start.observed_ref.as_deref() != Some(pr_ref)
        || row_at_tick_start.observed_pr
            != Some(ObservedPr {
                number: s.number,
                state: s.state,
            })
}

async fn record_observed(
    ctx: &PrWatcherContext,
    id: &str,
    shown: Option<PrStatus>,
    seen: PrObservation,
) -> Option<PrRecorded> {
    let (db, cache, wid) = (ctx.db.clone(), ctx.pr_cache.clone(), id.to_string());
    let written = tokio::task::spawn_blocking(move || {
        record_while_cached(&db, &cache, &wid, shown.as_ref(), &seen)
    })
    .await;
    match written {
        Ok(Ok(recorded)) => recorded,
        Ok(Err(e)) => {
            tracing::warn!("pr watch: recording {id}'s PR failed: {e}");
            Some(PrRecorded::default())
        }
        Err(e) => {
            tracing::warn!("pr watch: record task join error: {e}");
            Some(PrRecorded::default())
        }
    }
}

pub(crate) fn is_rate_limited(stderr: &str) -> bool {
    stderr.to_lowercase().contains("rate limit")
}

fn is_secondary_limit(stderr: &str) -> bool {
    stderr.to_lowercase().contains("secondary rate limit")
}

/// Settles PR records no live workstream tracks (opened elsewhere, or archived before the merge
/// was seen).
async fn sweep_records(
    ctx: &PrWatcherContext,
    gh: &Path,
    overlay: &[(String, String)],
    tracked: &HashSet<(String, u32)>,
    unresolved: &mut HashSet<PathBuf>,
) {
    let mut records = doc_status::unsettled_records(ctx.db.clone(), &ctx.config).await;
    records.retain(|r| {
        !unresolved.contains(&r.path) && !tracked.contains(&(r.project_path.clone(), r.number))
    });
    records.sort_by_key(|r| std::cmp::Reverse(r.number));
    for record in records.into_iter().take(RECORDS_PER_SWEEP) {
        let number = record.number;
        match pr::pr_state(
            gh,
            Path::new(&record.project_path),
            &number.to_string(),
            overlay,
        )
        .await
        {
            Ok(Some(state)) => {
                doc_status::settle_record(record.path, number, state).await;
            }
            Ok(None) => {
                unresolved.insert(record.path);
            }
            Err(e) if note_rate_limit(&ctx.budget, &e.to_string()).is_some() => return,
            Err(e) => {
                tracing::debug!("pr watch: looking up PR #{number} for its record failed: {e}")
            }
        }
    }
}

async fn poll_all(
    gh: &Path,
    items: Vec<(Workstream, String)>,
    overlay: &[(String, String)],
    budget: &Arc<PrBudget>,
    active: &HashSet<String>,
) -> Vec<(Workstream, String, PrLookup)> {
    use tokio::task::JoinSet;

    let mut set: JoinSet<(Workstream, String, PrLookup)> = JoinSet::new();
    let mut results = Vec::with_capacity(items.len());
    for (item, pr_ref) in items {
        if set.len() >= MAX_CONCURRENT
            && let Some(Ok(r)) = set.join_next().await
        {
            results.push(r);
        }
        let gh = gh.to_path_buf();
        let overlay = overlay.to_vec();
        let budget = budget.clone();
        let background = !active.contains(&item.id);
        set.spawn(async move {
            let lookup = workstream_pr(&gh, &item, &pr_ref, &overlay, &budget, background).await;
            (item, pr_ref, lookup)
        });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(r) = joined {
            results.push(r);
        }
    }
    results
}

/// A sign-in happens outside the app, so a signed-out answer is retried soon even in the
/// background.
fn retry_wait(cause: &PrLookupFailure, moved: bool, usual: Option<Duration>) -> Duration {
    let wait = usual.filter(|_| !moved).map_or_else(
        || if moved { MEDIUM } else { SLOW },
        |usual| usual.max(MEDIUM),
    );
    match cause {
        PrLookupFailure::SignedOut => wait.min(SLOW),
        _ => wait,
    }
}

fn cadence(status: &Option<PrStatus>, active: bool) -> Duration {
    match (active, status) {
        (false, Some(s)) if s.state == PrState::Open => BG_OPEN,
        (false, _) => BG_IDLE,
        (true, Some(s)) if s.state == PrState::Open && s.checks.pending > 0 => FAST,
        (true, Some(s)) if s.state == PrState::Open => MEDIUM,
        (true, _) => SLOW,
    }
}

fn next_tick(tracked: &HashMap<String, Tracked>, now: Instant, hold: Option<Instant>) -> Duration {
    let soonest = tracked
        .values()
        .filter(|t| t.settled.is_none())
        .map(|t| t.due)
        .min()
        .unwrap_or(now + SLOW);
    hold.map_or(soonest, |h| soonest.max(h))
        .saturating_duration_since(now)
        .clamp(MIN_TICK, SLOW)
}
