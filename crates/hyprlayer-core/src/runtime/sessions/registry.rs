use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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

#[derive(Default)]
pub struct SessionRegistry {
    live: Mutex<HashMap<String, LiveSession>>,
    op_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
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

    pub async fn remove(&self, id: &str) {
        let gone = self.live.lock().await.remove(id);
        drop(gone);
        self.op_locks.lock().await.remove(id);
    }

    pub async fn live_ids(&self) -> Vec<String> {
        self.live.lock().await.keys().cloned().collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::SessionEvent;
    use crate::error::Result;
    use hyprlayer_models::session::QuestionAnswers;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tokio::sync::broadcast;

    #[derive(Default)]
    struct Kills {
        hard: AtomicUsize,
        detached: AtomicUsize,
    }

    struct FakeDriver(Arc<Kills>);

    impl AgentDriver for FakeDriver {
        fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
            broadcast::channel(1).1
        }
        fn send_user_turn(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        fn respond_permission(&self, _: &str, _: bool, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        fn answer_question(&self, _: &str, _: QuestionAnswers) -> Result<()> {
            Ok(())
        }
        fn interrupt(&self) -> Result<()> {
            Ok(())
        }
        fn kill(&self) {
            self.0.hard.fetch_add(1, Ordering::SeqCst);
        }
        fn kill_detached(&self) {
            self.0.detached.fetch_add(1, Ordering::SeqCst);
        }
        fn pid(&self) -> Option<u32> {
            None
        }
    }

    async fn registry_with(n: usize, kills: &Arc<Kills>) -> SessionRegistry {
        let reg = SessionRegistry::new();
        for i in 0..n {
            reg.insert(format!("s{i}"), Arc::new(FakeDriver(kills.clone())), None)
                .await;
        }
        reg
    }

    #[tokio::test]
    async fn kill_all_blocking_detaches_every_live_session() {
        let kills = Arc::new(Kills::default());
        let reg = registry_with(3, &kills).await;

        reg.kill_all_blocking();

        assert_eq!(kills.detached.load(Ordering::SeqCst), 3);
        assert_eq!(kills.hard.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn kill_all_blocking_returns_promptly() {
        let kills = Arc::new(Kills::default());
        let reg = registry_with(1, &kills).await;

        let start = Instant::now();
        reg.kill_all_blocking();

        assert_eq!(kills.detached.load(Ordering::SeqCst), 1);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "blocked on exit"
        );
        assert_eq!(reg.live_ids().await.len(), 1);
    }

    #[tokio::test]
    async fn kill_all_blocking_on_an_empty_registry_is_a_no_op() {
        let reg = SessionRegistry::new();
        reg.kill_all_blocking();
        assert!(reg.live_ids().await.is_empty());
    }

    #[tokio::test]
    async fn kill_all_blocking_skips_a_held_lock_instead_of_hanging() {
        let kills = Arc::new(Kills::default());
        let reg = registry_with(1, &kills).await;

        let guard = reg.live.lock().await;
        reg.kill_all_blocking();
        drop(guard);

        assert_eq!(kills.detached.load(Ordering::SeqCst), 0);
    }
}
