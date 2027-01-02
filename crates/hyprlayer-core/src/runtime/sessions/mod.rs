mod context;
pub mod delivery;
mod followup;
pub(crate) mod forwarder;
pub(crate) mod glance;
pub(crate) mod goal_loop;
pub(crate) mod held;
pub(super) mod launch;
pub(crate) mod lead_codex_home;
pub(crate) mod lead_summary;
mod recap;
pub mod registry;
mod sent_docs;
mod service;
pub(crate) mod titles;
pub(crate) mod wake;
mod workflow_bridge;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc};

use hyprlayer_models::{ClientRef, CutBy, RuntimeEvent, SessionEvent, SessionGlance, SessionTurns};

use crate::agent::AgentDriver;
use crate::error::{CoreError, Result};
use crate::runtime::attribution::DocAttribution;
use crate::store::{Db, LogCursor, SessionLogEntry};

pub use delivery::{LiveReceiver, SessionAttachment, SessionStreamError};
pub use forwarder::ActorRevState;
pub(crate) use forwarder::{Answers, OnCut};
pub use held::MessageSender;
pub use registry::{ResumeWaitGuard, StopWatch};
pub(crate) use sent_docs::SentDocs;
pub use service::{
    ActiveSession, LaunchAndConverseParams, LaunchSessionParams, RewindSessionOutcome,
    RewindSessionRequest, SendContext, SessionLineage, SessionService, StartStageSessionRequest,
    StartedStageSession,
};

const STOP_POLL: Duration = Duration::from_millis(20);

pub(crate) struct SessionActors {
    db: Arc<Db>,
    events: broadcast::Sender<RuntimeEvent>,
    attribution: Option<Arc<DocAttribution>>,
    handles: Arc<AsyncMutex<HashMap<String, forwarder::ActorHandle>>>,
    stopping: Arc<AtomicBool>,
    reaper: mpsc::UnboundedSender<String>,
    retiring: StdMutex<Option<mpsc::UnboundedReceiver<String>>>,
    glances: glance::Glances,
    pub(crate) sent_docs: SentDocs,
}

impl SessionActors {
    pub(crate) fn new(
        db: Arc<Db>,
        events: broadcast::Sender<RuntimeEvent>,
        attribution: Option<Arc<DocAttribution>>,
    ) -> Self {
        let (reaper, retiring) = mpsc::unbounded_channel();
        Self {
            db,
            events,
            attribution,
            handles: Arc::default(),
            stopping: Arc::default(),
            reaper,
            retiring: StdMutex::new(Some(retiring)),
            glances: Arc::default(),
            sent_docs: SentDocs::default(),
        }
    }

    /// The glance its actor last published; `None` before any actor ran for it.
    pub(crate) fn glance(&self, session_id: &str) -> Option<SessionGlance> {
        self.glances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    /// Drops the glances of sessions no longer live.
    pub(crate) fn retain_glances(&self, live: &[String]) {
        self.glances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, _| live.contains(id));
    }

    // WHY: a stop whose turn end is not stored reads after a restart as a turn the server cut off,
    // and is woken to go on.
    pub(crate) async fn stops_landed(&self) {
        while self.a_stop_is_landing().await {
            tokio::time::sleep(STOP_POLL).await;
        }
    }

    async fn a_stop_is_landing(&self) -> bool {
        let handles = self.handles.lock().await;
        for handle in handles.values() {
            if handle.stop_is_landing().await {
                return true;
            }
        }
        false
    }

    pub(crate) async fn save_replies(&self) {
        let handles = self.handles.lock().await;
        for handle in handles.values() {
            let _ = handle.save_reply().await;
        }
    }

    pub(crate) fn server_stopping(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    fn spawn_actor(&self, session_id: &str) -> forwarder::ActorHandle {
        if let Some(retiring) = self.retiring.lock().ok().and_then(|mut rx| rx.take()) {
            tokio::spawn(retire_idle(self.handles.clone(), retiring));
        }
        forwarder::spawn(
            session_id.to_string(),
            self.db.clone(),
            self.events.clone(),
            self.attribution.clone(),
            self.stopping.clone(),
            self.reaper.clone(),
            self.glances.clone(),
            self.sent_docs.clone(),
        )
    }

    /// A client read must not leave an actor behind for an id with no session.
    async fn known_actor<'a>(
        &self,
        handles: &'a mut HashMap<String, forwarder::ActorHandle>,
        session_id: &str,
    ) -> Result<&'a forwarder::ActorHandle> {
        if !handles.contains_key(session_id) {
            let (db, id) = (self.db.clone(), session_id.to_string());
            if service::blocking(move || db.get_session(&id))
                .await?
                .is_none()
            {
                return Err(CoreError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }
            handles.insert(session_id.to_string(), self.spawn_actor(session_id));
        }
        Ok(handles.get(session_id).expect("just inserted above"))
    }

    pub(crate) async fn ingress(&self, session_id: &str) -> forwarder::Ingress {
        let mut handles = self.handles.lock().await;
        if let Some(handle) = handles.get(session_id) {
            return handle.ingress.clone();
        }
        let handle = self.spawn_actor(session_id);
        let sender = handle.ingress.clone();
        handles.insert(session_id.to_string(), handle);
        sender
    }

    pub(crate) async fn attach(
        &self,
        session_id: &str,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let mut handles = self.handles.lock().await;
        let handle = self.known_actor(&mut handles, session_id).await?;
        handle.attach(echo_user_messages).await
    }

    pub(crate) async fn log_after(
        &self,
        session_id: &str,
        caller_epoch: u64,
        after_seq: Option<i64>,
    ) -> Result<Vec<SessionLogEntry>> {
        let mut handles = self.handles.lock().await;
        let handle = self.known_actor(&mut handles, session_id).await?;
        handle.log_after(caller_epoch, after_seq).await
    }

    pub(crate) async fn attach_after(
        &self,
        session_id: &str,
        caller_epoch: u64,
        after_seq: Option<i64>,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let mut handles = self.handles.lock().await;
        let handle = self.known_actor(&mut handles, session_id).await?;
        handle
            .attach_after(caller_epoch, after_seq, echo_user_messages)
            .await
    }

    pub(crate) async fn attach_from(
        &self,
        session_id: &str,
        cursor: LogCursor,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let mut handles = self.handles.lock().await;
        let handle = self.known_actor(&mut handles, session_id).await?;
        handle.attach_from(cursor, echo_user_messages).await
    }

    pub(crate) async fn rewind(
        &self,
        session_id: &str,
        cutoff: i64,
        live: Option<(Arc<dyn AgentDriver>, usize)>,
        waiting: Vec<String>,
    ) -> Result<forwarder::RewindOutcome> {
        let mut handles = self.handles.lock().await;
        if !handles.contains_key(session_id) {
            handles.insert(session_id.to_string(), self.spawn_actor(session_id));
        }
        let handle = handles.get(session_id).expect("just inserted above");
        handle.rewind(cutoff, live, waiting).await
    }

    pub(crate) async fn log(&self, session_id: &str, event: SessionEvent) {
        let handles = self.handles.lock().await;
        if let Some(handle) = handles.get(session_id) {
            let _ = handle.ingress.send(event).await;
            let _ = handle.settle_arrivals().await;
        }
    }

    pub(crate) async fn restore_after_failed_relaunch(
        &self,
        session_id: &str,
        cutoff: i64,
        removed: Vec<crate::store::StoredEvent>,
        removed_stops: Vec<crate::store::SessionStop>,
    ) -> Result<()> {
        let handles = self.handles.lock().await;
        match handles.get(session_id) {
            Some(handle) => {
                handle
                    .restore_after_failed_relaunch(cutoff, removed, removed_stops)
                    .await
            }
            None => Ok(()),
        }
    }

    pub(crate) async fn record_stop(&self, session_id: &str, driver: Arc<dyn AgentDriver>) {
        let handles = self.handles.lock().await;
        if let Some(handle) = handles.get(session_id) {
            handle.record_stop(driver).await;
        }
    }

    pub(crate) async fn keep_streams_across_exit(&self, session_id: &str) -> Result<()> {
        match self.handles.lock().await.get(session_id) {
            Some(handle) => handle.keep_streams_across_exit().await,
            None => Ok(()),
        }
    }

    pub(crate) async fn settle_arrivals(&self, session_id: &str) -> Result<()> {
        match self.handles.lock().await.get(session_id) {
            Some(handle) => handle.settle_arrivals().await,
            None => Ok(()),
        }
    }

    pub(crate) async fn settle_on_detach(&self, session_id: &str) -> Result<()> {
        match self.handles.lock().await.get(session_id) {
            Some(handle) => handle.settle_on_detach().await,
            None => Ok(()),
        }
    }

    pub(crate) async fn end_kept_streams(&self, session_id: &str) -> Result<()> {
        match self.handles.lock().await.get(session_id) {
            Some(handle) => handle.end_kept_streams().await,
            None => Ok(()),
        }
    }

    pub(crate) async fn launched(
        &self,
        session_id: &str,
        driver: &Arc<dyn AgentDriver>,
        workflow: workflow_bridge::WorkflowChannel,
    ) -> Result<context::LaunchId> {
        let mut handles = self.handles.lock().await;
        if !handles.contains_key(session_id) {
            handles.insert(session_id.to_string(), self.spawn_actor(session_id));
        }
        let handle = handles.get(session_id).expect("just inserted above");
        handle.launched(Arc::downgrade(driver), workflow).await
    }

    pub(crate) async fn refresh_context(&self, session_id: &str) {
        if let Some(handle) = self.handles.lock().await.get(session_id) {
            handle.refresh_context();
        }
    }

    pub(crate) async fn reserve_user_turn(
        &self,
        session_id: &str,
        client_message_id: String,
        answers: Option<Answers>,
        author: Option<ClientRef>,
        replay: bool,
    ) -> Result<()> {
        let mut handles = self.handles.lock().await;
        if !handles.contains_key(session_id) {
            handles.insert(session_id.to_string(), self.spawn_actor(session_id));
        }
        let handle = handles.get(session_id).expect("just inserted above");
        handle
            .reserve_user_turn(client_message_id, answers, author, replay)
            .await
    }

    pub(crate) async fn took_in(&self, session_id: &str, client_message_id: &str) -> bool {
        let handles = self.handles.lock().await;
        match handles.get(session_id) {
            Some(handle) => handle
                .took_in(client_message_id.to_string())
                .await
                .unwrap_or(false),
            None => false,
        }
    }

    pub(crate) async fn release_user_turn(&self, session_id: &str, client_message_id: String) {
        let mut handles = self.handles.lock().await;
        if !handles.contains_key(session_id) {
            handles.insert(session_id.to_string(), self.spawn_actor(session_id));
        }
        let handle = handles.get(session_id).expect("just inserted above");
        handle.release_user_turn(client_message_id).await;
    }

    pub(crate) async fn list_turns(
        &self,
        session_id: &str,
        cursor: LogCursor,
        limit: u32,
        caller: Option<String>,
        open: Vec<String>,
    ) -> Result<SessionTurns> {
        let mut handles = self.handles.lock().await;
        let handle = self.known_actor(&mut handles, session_id).await?;
        handle.list_turns(cursor, limit, caller, open).await
    }

    /// Interrupts or kills the harness. With no actor running no turn is open, so nothing is cut.
    pub(crate) async fn cut(
        &self,
        session_id: &str,
        driver: Arc<dyn AgentDriver>,
        how: forwarder::Halt,
        on_cut: Option<forwarder::OnCut>,
    ) -> Result<Option<f64>> {
        let handles = self.handles.lock().await;
        if let Some(cut) = match handles.get(session_id) {
            Some(handle) => handle.cut(driver.clone(), how, on_cut).await,
            None => None,
        } {
            return cut;
        }
        match how {
            forwarder::Halt::Kill => {
                driver.kill();
                Ok(None)
            }
            forwarder::Halt::Interrupt(_) => driver.interrupt().map(|()| None),
        }
    }

    pub(crate) async fn note_cut(&self, session_id: &str, by: CutBy) {
        let handles = self.handles.lock().await;
        if let Some(handle) = handles.get(session_id) {
            handle.note_cut(by).await;
        }
    }

    pub(crate) async fn last_cut(&self, session_id: &str) -> Option<CutBy> {
        let handles = self.handles.lock().await;
        handles.get(session_id)?.last_cut().await
    }

    /// Stops a deleted session's actor: its control channel closes, ending its open streams.
    pub(crate) async fn remove(&self, session_id: &str) {
        self.handles.lock().await.remove(session_id);
        self.sent_docs.forget_session(session_id);
    }

    /// Asks only a running actor: a revision read must not spawn one.
    pub(crate) async fn rev_state(
        &self,
        session_id: &str,
        caller: Option<String>,
    ) -> Option<ActorRevState> {
        let handles = self.handles.lock().await;
        handles.get(session_id)?.rev_state(caller).await.ok()
    }
}

/// Under the registry lock, so no call can reach an actor between its consent and its removal.
async fn retire_idle(
    handles: Arc<AsyncMutex<HashMap<String, forwarder::ActorHandle>>>,
    mut retiring: mpsc::UnboundedReceiver<String>,
) {
    while let Some(session_id) = retiring.recv().await {
        let mut handles = handles.lock().await;
        let retired = match handles.get(&session_id) {
            Some(handle) => handle.retire().await,
            None => false,
        };
        if retired {
            handles.remove(&session_id);
        }
    }
}
