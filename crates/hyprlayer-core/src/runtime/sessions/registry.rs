use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Instant;

use tokio::sync::Mutex;

use crate::agent::AgentDriver;
use crate::claude::PermissionMode;

struct LiveSession {
    driver: Arc<dyn AgentDriver>,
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
pub struct SessionRegistry {
    live: Mutex<HashMap<String, LiveSession>>,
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
        self.live.lock().await.insert(
            id,
            LiveSession {
                driver,
                permission_mode,
                handed: HashSet::new(),
                background: None,
                lead: None,
            },
        );
    }

    pub(crate) async fn background(&self, id: &str, seq: i64) -> Option<bool> {
        let known = self.live.lock().await.get(id)?.background?;
        (known.0 == seq).then_some(known.1)
    }

    pub(crate) async fn set_background(&self, id: &str, seq: i64, pending: bool) {
        if let Some(session) = self.live.lock().await.get_mut(id) {
            session.background = Some((seq, pending));
        }
    }

    pub(crate) async fn set_lead_launch(&self, id: &str, launch: LeadLaunch) {
        if let Some(session) = self.live.lock().await.get_mut(id) {
            session.lead = Some(launch);
        }
    }

    pub(crate) async fn lead_launch(&self, id: &str) -> Option<LeadLaunch> {
        self.live.lock().await.get(id)?.lead.clone()
    }

    pub(crate) async fn ask_lead_restart(&self, id: &str) {
        if let Some(lead) = self
            .live
            .lock()
            .await
            .get_mut(id)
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
        self.live.lock().await.get(id).map(|s| s.driver.clone())
    }

    /// Gives `nonce` to `driver`; false when that harness already has it. One the registry no
    /// longer holds claims nothing: its send fails or is recovered.
    pub(crate) async fn claim(&self, id: &str, driver: &Arc<dyn AgentDriver>, nonce: &str) -> bool {
        self.live
            .lock()
            .await
            .get_mut(id)
            .filter(|s| Arc::ptr_eq(&s.driver, driver))
            .is_none_or(|s| s.handed.insert(nonce.to_string()))
    }

    pub(crate) async fn was_handed(&self, id: &str, nonce: &str) -> bool {
        (self.live.lock().await.get(id)).is_some_and(|s| s.handed.contains(nonce))
    }

    pub(crate) async fn any_handed(&self, nonce: &str) -> bool {
        (self.live.lock().await.values()).any(|s| s.handed.contains(nonce))
    }

    /// For a message the harness refused or dropped, so it may be given it again.
    pub(crate) async fn unclaim(&self, id: &str, nonce: &str) {
        if let Some(session) = self.live.lock().await.get_mut(id) {
            session.handed.remove(nonce);
        }
    }

    pub async fn permission_mode(&self, id: &str) -> Option<PermissionMode> {
        self.live
            .lock()
            .await
            .get(id)
            .and_then(|s| s.permission_mode)
    }

    pub async fn set_permission_mode(&self, id: &str, mode: PermissionMode) {
        if let Some(session) = self.live.lock().await.get_mut(id) {
            session.permission_mode = Some(mode);
        }
    }

    pub async fn restore_permission_mode(&self, id: &str, mode: Option<PermissionMode>) {
        if let Some(session) = self.live.lock().await.get_mut(id) {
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
            let mut live = self.live.lock().await;
            live.get(id)
                .is_some_and(|session| Weak::ptr_eq(&Arc::downgrade(&session.driver), driver))
                .then(|| live.remove(id))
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
        self.live.lock().await.keys().cloned().collect()
    }

    pub async fn live_drivers(&self) -> Vec<(String, Arc<dyn AgentDriver>)> {
        let live = self.live.lock().await;
        live.iter()
            .map(|(id, session)| (id.clone(), session.driver.clone()))
            .collect()
    }

    pub(crate) async fn session_of(&self, pid: u32) -> Option<String> {
        let live = self.live.lock().await;
        live.iter()
            .find(|(_, session)| session.driver.pid() == Some(pid))
            .map(|(id, _)| id.clone())
    }

    /// How many were killed, or `None` when the registry was busy and none were.
    pub fn kill_all_blocking(&self) -> Option<usize> {
        let Ok(live) = self.live.try_lock() else {
            tracing::warn!("session registry busy at shutdown; its agents were not killed");
            return None;
        };
        for session in live.values() {
            session.driver.kill_detached();
        }
        Some(live.len())
    }
}
