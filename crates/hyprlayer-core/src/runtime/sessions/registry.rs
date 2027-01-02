use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Instant;

use hyprlayer_models::PermissionMode;
use tokio::sync::{Mutex, watch};

use crate::agent::AgentDriver;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunState {
    Running,
    Stopping,
}

pub(crate) enum LiveState {
    Running,
    Stopping {
        driver: Arc<dyn AgentDriver>,
        exited: watch::Receiver<bool>,
    },
    None,
}

pub(crate) enum MarkStopping {
    Killing {
        driver: Arc<dyn AgentDriver>,
        was_running: bool,
    },
    CancelledWaiting,
    NotFound,
}

pub struct StopWatch {
    seq: u64,
    rx: watch::Receiver<u64>,
}

impl StopWatch {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn was_stopped(&self) -> bool {
        *self.rx.borrow() != self.seq
    }

    pub(crate) async fn stopped(&mut self) {
        let seq = self.seq;
        let _ = self.rx.wait_for(|current| *current != seq).await;
    }
}

pub struct ResumeWaitGuard {
    state: Arc<Mutex<State>>,
    session_id: String,
}

impl Drop for ResumeWaitGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.try_lock() {
            state.finish_waiting(&self.session_id);
        } else {
            let state = self.state.clone();
            let id = self.session_id.clone();
            tokio::spawn(async move {
                state.lock().await.finish_waiting(&id);
            });
        }
    }
}

struct LiveSession {
    driver: Arc<dyn AgentDriver>,
    state: RunState,
    exited: watch::Sender<bool>,
    permission_mode: Option<PermissionMode>,
    /// Nonces of the held messages this harness has been given.
    handed: HashSet<String>,
    /// Whether a background task was open when the log ended at this sequence.
    background: Option<(i64, bool)>,
    lead: Option<LeadLaunch>,
}

/// What a Lead's harness was launched with, so a change relaunches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeadLaunch {
    pub project_path: String,
    pub prompt: String,
    /// A person's Restart that came mid-turn, waiting for the next one.
    pub restart_asked: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StartCrashes {
    pub count: u32,
    pub last: Instant,
}

#[derive(Default)]
struct State {
    live: HashMap<String, LiveSession>,
    stops: HashMap<String, watch::Sender<u64>>,
    waiting: HashMap<String, usize>,
}

impl State {
    fn bump_stop(&mut self, id: &str) {
        let tx = self
            .stops
            .entry(id.to_string())
            .or_insert_with(|| watch::channel(0).0);
        tx.send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    fn stop_seq(&self, id: &str) -> u64 {
        self.stops.get(id).map_or(0, |tx| *tx.borrow())
    }

    fn finish_waiting(&mut self, id: &str) {
        if let Some(count) = self.waiting.get_mut(id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.waiting.remove(id);
            }
        }
        self.prune_stop(id);
    }

    fn prune_stop(&mut self, id: &str) {
        let idle = !self.live.contains_key(id) && !self.waiting.contains_key(id);
        if idle
            && self
                .stops
                .get(id)
                .is_some_and(|tx| tx.receiver_count() == 0)
        {
            self.stops.remove(id);
        }
    }
}

#[derive(Default)]
pub struct SessionRegistry {
    state: Arc<Mutex<State>>,
    op_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    start_crashes: Mutex<HashMap<String, StartCrashes>>,
    chosen_lead_modes: Mutex<HashMap<String, PermissionMode>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn insert(
        &self,
        id: String,
        driver: Arc<dyn AgentDriver>,
        permission_mode: Option<PermissionMode>,
    ) {
        let _ = self
            .insert_if_unstopped(id, driver, permission_mode, None)
            .await;
    }

    pub(crate) async fn insert_if_unstopped(
        &self,
        id: String,
        driver: Arc<dyn AgentDriver>,
        permission_mode: Option<PermissionMode>,
        expected_stop: Option<u64>,
    ) -> bool {
        let mut state = self.state.lock().await;
        if let Some(expected) = expected_stop
            && state.stop_seq(&id) != expected
        {
            return false;
        }
        let (exited, _) = watch::channel(false);
        state.live.insert(
            id,
            LiveSession {
                driver,
                state: RunState::Running,
                exited,
                permission_mode,
                handed: HashSet::new(),
                background: None,
                lead: None,
            },
        );
        true
    }

    pub(crate) async fn begin_resume(&self, id: &str) -> (ResumeWaitGuard, StopWatch) {
        let mut state = self.state.lock().await;
        *state.waiting.entry(id.to_string()).or_insert(0) += 1;
        let tx = state
            .stops
            .entry(id.to_string())
            .or_insert_with(|| watch::channel(0).0);
        let seq = *tx.borrow();
        let rx = tx.subscribe();
        drop(state);
        (
            ResumeWaitGuard {
                state: self.state.clone(),
                session_id: id.to_string(),
            },
            StopWatch { seq, rx },
        )
    }

    pub(crate) async fn stop_seq(&self, id: &str) -> u64 {
        self.state.lock().await.stop_seq(id)
    }

    pub(crate) async fn live_state(&self, id: &str) -> LiveState {
        let state = self.state.lock().await;
        match state.live.get(id) {
            Some(session) if session.state == RunState::Running => LiveState::Running,
            Some(session) => LiveState::Stopping {
                driver: session.driver.clone(),
                exited: session.exited.subscribe(),
            },
            None => LiveState::None,
        }
    }

    pub(crate) async fn mark_stopping(&self, id: &str) -> MarkStopping {
        let mut state = self.state.lock().await;
        if let Some(session) = state.live.get_mut(id) {
            let was_running = session.state == RunState::Running;
            session.state = RunState::Stopping;
            let driver = session.driver.clone();
            state.bump_stop(id);
            return MarkStopping::Killing {
                driver,
                was_running,
            };
        }
        if state.waiting.get(id).copied().unwrap_or(0) > 0 {
            state.bump_stop(id);
            return MarkStopping::CancelledWaiting;
        }
        MarkStopping::NotFound
    }

    pub(crate) async fn restore_running(&self, id: &str, driver: &Arc<dyn AgentDriver>) {
        let mut state = self.state.lock().await;
        if let Some(session) = state.live.get_mut(id)
            && Arc::ptr_eq(&session.driver, driver)
        {
            session.state = RunState::Running;
        }
    }

    pub(crate) async fn mark_stopping_any(
        &self,
        id: &str,
        cancel_waiting: bool,
    ) -> Option<(Arc<dyn AgentDriver>, watch::Receiver<bool>)> {
        let mut state = self.state.lock().await;
        if cancel_waiting {
            state.bump_stop(id);
        }
        let session = state.live.get_mut(id)?;
        session.state = RunState::Stopping;
        Some((session.driver.clone(), session.exited.subscribe()))
    }

    pub(crate) async fn any_driver(
        &self,
        id: &str,
    ) -> Option<(Arc<dyn AgentDriver>, watch::Receiver<bool>)> {
        let state = self.state.lock().await;
        let session = state.live.get(id)?;
        Some((session.driver.clone(), session.exited.subscribe()))
    }

    pub(crate) async fn has_process(&self, id: &str) -> bool {
        self.state.lock().await.live.contains_key(id)
    }

    pub(crate) async fn background(&self, id: &str, seq: i64) -> Option<bool> {
        let state = self.state.lock().await;
        let session = state.live.get(id)?;
        let known = (session.state == RunState::Running).then_some(session.background?)?;
        (known.0 == seq).then_some(known.1)
    }

    pub(crate) async fn set_background(&self, id: &str, seq: i64, pending: bool) {
        if let Some(session) = self.state.lock().await.live.get_mut(id) {
            session.background = Some((seq, pending));
        }
    }

    pub(crate) async fn set_lead_launch(&self, id: &str, launch: LeadLaunch) {
        if let Some(session) = self.state.lock().await.live.get_mut(id) {
            session.lead = Some(launch);
        }
    }

    pub(crate) async fn lead_launch(&self, id: &str) -> Option<LeadLaunch> {
        self.state
            .lock()
            .await
            .live
            .get(id)
            .filter(|s| s.state == RunState::Running)?
            .lead
            .clone()
    }

    pub(crate) async fn ask_lead_restart(&self, id: &str) {
        if let Some(lead) = self
            .state
            .lock()
            .await
            .live
            .get_mut(id)
            .filter(|s| s.state == RunState::Running)
            .and_then(|s| s.lead.as_mut())
        {
            lead.restart_asked = true;
        }
    }

    pub async fn op_lock(&self, id: &str) -> Arc<Mutex<()>> {
        self.op_locks
            .lock()
            .await
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn get(&self, id: &str) -> Option<Arc<dyn AgentDriver>> {
        self.state
            .lock()
            .await
            .live
            .get(id)
            .filter(|s| s.state == RunState::Running)
            .map(|s| s.driver.clone())
    }

    /// Gives `nonce` to `driver`; false when that harness already has it. One the registry no
    /// longer holds claims nothing: its send fails or is recovered.
    pub(crate) async fn claim(&self, id: &str, driver: &Arc<dyn AgentDriver>, nonce: &str) -> bool {
        self.state
            .lock()
            .await
            .live
            .get_mut(id)
            .filter(|s| Arc::ptr_eq(&s.driver, driver))
            .is_none_or(|s| s.handed.insert(nonce.to_string()))
    }

    pub(crate) async fn was_handed(&self, id: &str, nonce: &str) -> bool {
        (self.state.lock().await.live.get(id)).is_some_and(|s| s.handed.contains(nonce))
    }

    pub(crate) async fn any_handed(&self, nonce: &str) -> bool {
        (self.state.lock().await.live.values()).any(|s| s.handed.contains(nonce))
    }

    /// For a message the harness refused or dropped, so it may be given it again.
    pub(crate) async fn unclaim(&self, id: &str, nonce: &str) {
        if let Some(session) = self.state.lock().await.live.get_mut(id) {
            session.handed.remove(nonce);
        }
    }

    pub async fn permission_mode(&self, id: &str) -> Option<PermissionMode> {
        self.state
            .lock()
            .await
            .live
            .get(id)
            .filter(|s| s.state == RunState::Running)
            .and_then(|s| s.permission_mode)
    }

    pub async fn set_permission_mode(&self, id: &str, mode: PermissionMode) {
        if let Some(session) = self.state.lock().await.live.get_mut(id) {
            session.permission_mode = Some(mode);
        }
    }

    pub async fn restore_permission_mode(&self, id: &str, mode: Option<PermissionMode>) {
        if let Some(session) = self.state.lock().await.live.get_mut(id) {
            session.permission_mode = mode;
        }
    }

    pub(crate) async fn chosen_lead_mode(&self, id: &str) -> Option<PermissionMode> {
        self.chosen_lead_modes.lock().await.get(id).copied()
    }

    pub(crate) async fn choose_lead_mode(&self, id: &str, mode: PermissionMode) {
        (self.chosen_lead_modes.lock().await).insert(id.to_string(), mode);
    }

    pub(crate) async fn forget_chosen_lead_modes(&self) {
        self.chosen_lead_modes.lock().await.clear();
    }

    pub(crate) async fn remove(&self, id: &str, driver: &Weak<dyn AgentDriver>) {
        let gone = {
            let mut state = self.state.lock().await;
            let removed = state
                .live
                .get(id)
                .is_some_and(|session| Weak::ptr_eq(&Arc::downgrade(&session.driver), driver))
                .then(|| state.live.remove(id))
                .flatten();
            if let Some(session) = &removed {
                let _ = session.exited.send(true);
                state.prune_stop(id);
            }
            removed
        };
        drop(gone);
        self.op_locks
            .lock()
            .await
            .retain(|held, lock| held != id || Arc::strong_count(lock) > 1);
    }

    pub(crate) async fn crashed_at_start(&self, id: &str) -> u32 {
        let mut crashes = self.start_crashes.lock().await;
        let entry = crashes.entry(id.to_string()).or_insert(StartCrashes {
            count: 0,
            last: Instant::now(),
        });
        entry.count += 1;
        entry.last = Instant::now();
        entry.count
    }

    pub(crate) async fn start_crashes(&self, id: &str) -> Option<StartCrashes> {
        self.start_crashes.lock().await.get(id).copied()
    }

    pub(crate) async fn forget_start_crashes(&self, id: &str) {
        self.start_crashes.lock().await.remove(id);
    }

    pub async fn live_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .await
            .live
            .iter()
            .filter(|(_, session)| session.state == RunState::Running)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub async fn process_ids(&self) -> Vec<String> {
        self.state.lock().await.live.keys().cloned().collect()
    }

    pub async fn has_any_process(&self) -> bool {
        !self.state.lock().await.live.is_empty()
    }

    pub async fn live_drivers(&self) -> Vec<(String, Arc<dyn AgentDriver>)> {
        let state = self.state.lock().await;
        state
            .live
            .iter()
            .map(|(id, session)| (id.clone(), session.driver.clone()))
            .collect()
    }

    pub(crate) async fn session_of(&self, pid: u32) -> Option<String> {
        let state = self.state.lock().await;
        state
            .live
            .iter()
            .find(|(_, session)| session.driver.pid() == Some(pid))
            .map(|(id, _)| id.clone())
    }

    /// How many were killed, or `None` when the registry was busy and none were.
    pub fn kill_all_blocking(&self) -> Option<usize> {
        let Ok(mut state) = self.state.try_lock() else {
            tracing::warn!("session registry busy at shutdown; its agents were not killed");
            return None;
        };
        let ids: Vec<String> = state.live.keys().cloned().collect();
        for session in state.live.values_mut() {
            session.state = RunState::Stopping;
            session.driver.kill_detached();
        }
        for id in &ids {
            state.bump_stop(id);
        }
        Some(ids.len())
    }
}
