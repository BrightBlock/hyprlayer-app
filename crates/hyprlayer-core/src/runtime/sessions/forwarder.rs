use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, oneshot};

use hyprlayer_models::{
    Asking, ClientRef, ContextBreakdown, CutBy, GoalStatus, RevisedTurn, RuntimeEvent,
    SessionTurns, UiRequest,
    session::{PriorTurns, WITHDRAWN},
};

use crate::agent::{AgentDriver, LiveRewind};
use crate::claude::{ExitOutcome, SessionEvent, SessionState, TurnStatus};
use crate::error::{CoreError, Result};
use crate::runtime::agent_control::spawn::agent_label;
use crate::runtime::attribution::{self, DocAttribution};
use crate::store::session_event_codec::{decode_raw_event, encode_raw_event};
use crate::store::{
    ApplySessionEventOutcome, AskedRewind, Db, FieldOp, HeldRelease, LogCursor, MeasuredContext,
    PageFrom, Rewind, SessionLogEntry, SessionRowMutation, SessionStop, StoredEvent,
};

use super::context::{ContextMeter, LaunchId};
use super::delivery::{INGRESS_CAPACITY, LiveAttachment, SessionAttachment, SessionDelivery};
use super::glance::{self, ContextFate, GlanceFold, Glances};
use super::sent_docs::SentDocs;
use super::service::blocking;
use super::workflow_bridge::{self, WorkflowChannel};

pub(crate) struct RewindOutcome {
    pub live: Option<LiveRewind>,
    pub epoch: u64,
    pub restart_seq: i64,
    pub removed: Vec<StoredEvent>,
    pub removed_stops: Vec<SessionStop>,
    pub taken_back: Vec<String>,
}

/// Told the turn an interrupt or kill is about to cut, before the harness hears of it.
pub(crate) type OnCut = Box<dyn FnOnce(f64) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Halt {
    Interrupt(CutBy),
    Kill,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Answers {
    pub rev: u64,
    pub now: bool,
}

pub(crate) enum Control {
    Attach {
        echo_user_messages: bool,
        reply: oneshot::Sender<Result<SessionAttachment>>,
    },
    LogAfter {
        caller_epoch: u64,
        after_seq: Option<i64>,
        reply: oneshot::Sender<Result<Vec<SessionLogEntry>>>,
    },
    AttachAfter {
        caller_epoch: u64,
        after_seq: Option<i64>,
        echo_user_messages: bool,
        reply: oneshot::Sender<Result<SessionAttachment>>,
    },
    AttachFrom {
        cursor: LogCursor,
        echo_user_messages: bool,
        reply: oneshot::Sender<Result<SessionAttachment>>,
    },
    Rewind {
        cutoff: i64,
        live: Option<(Arc<dyn AgentDriver>, usize)>,
        waiting: Vec<String>,
        reply: oneshot::Sender<Result<RewindOutcome>>,
    },
    RestoreAfterFailedRelaunch {
        cutoff: i64,
        removed: Vec<StoredEvent>,
        removed_stops: Vec<SessionStop>,
        reply: oneshot::Sender<Result<()>>,
    },
    RecordStop {
        driver: Arc<dyn AgentDriver>,
        reply: oneshot::Sender<()>,
    },
    /// Interrupts or kills the harness between events, so the turn it cuts is the one open now.
    Cut {
        driver: Arc<dyn AgentDriver>,
        how: Halt,
        on_cut: Option<OnCut>,
        reply: oneshot::Sender<Result<Option<f64>>>,
    },
    NoteCut {
        by: CutBy,
        reply: oneshot::Sender<()>,
    },
    StopIsLanding {
        reply: oneshot::Sender<bool>,
    },
    LastCut {
        reply: oneshot::Sender<Option<CutBy>>,
    },
    Launched {
        driver: Weak<dyn AgentDriver>,
        workflow: WorkflowChannel,
        reply: oneshot::Sender<LaunchId>,
    },
    RefreshContext,
    // WHY: controls overtake events, so a reader of the stored log first has the queued ones stored.
    SettleArrivals {
        reply: oneshot::Sender<()>,
    },
    SaveReply {
        reply: oneshot::Sender<()>,
    },
    KeepStreamsAcrossExit {
        reply: oneshot::Sender<()>,
    },
    SettleOnDetach {
        reply: oneshot::Sender<()>,
    },
    EndKeptStreams {
        reply: oneshot::Sender<()>,
    },
    ReserveUserTurn {
        client_message_id: String,
        answers: Option<Answers>,
        author: Option<ClientRef>,
        replay: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    ReleaseUserTurn {
        client_message_id: String,
    },
    TookIn {
        client_message_id: String,
        reply: oneshot::Sender<bool>,
    },
    ListTurns {
        cursor: LogCursor,
        limit: u32,
        caller: Option<String>,
        open: Vec<String>,
        reply: oneshot::Sender<Result<SessionTurns>>,
    },
    RevState {
        caller: Option<String>,
        reply: oneshot::Sender<ActorRevState>,
    },
    Retire {
        reply: oneshot::Sender<bool>,
    },
}

/// A live actor's revision state as `caller` sees it; "working" is its `in_turn` (R1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActorRevState {
    pub rev: u64,
    pub reset_rev: u64,
    pub working: bool,
    pub in_flight: u32,
}

pub(crate) struct Arrival {
    event: SessionEvent,
    from: Option<LaunchId>,
}

#[derive(Clone)]
pub(crate) struct Ingress {
    tx: mpsc::Sender<Arrival>,
    from: Option<LaunchId>,
}

impl Ingress {
    pub(crate) fn of_launch(self, launch: LaunchId) -> Self {
        Self {
            from: Some(launch),
            ..self
        }
    }

    pub(crate) async fn send(&self, event: SessionEvent) -> Result<()> {
        let from = self.from;
        let sent = self.tx.send(Arrival { event, from }).await;
        sent.map_err(|_| actor_gone())
    }
}

pub(crate) struct ActorHandle {
    pub ingress: Ingress,
    control: mpsc::UnboundedSender<Control>,
}

impl ActorHandle {
    pub(crate) async fn attach(&self, echo_user_messages: bool) -> Result<SessionAttachment> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::Attach {
                echo_user_messages,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn log_after(
        &self,
        caller_epoch: u64,
        after_seq: Option<i64>,
    ) -> Result<Vec<SessionLogEntry>> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::LogAfter {
                caller_epoch,
                after_seq,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn attach_after(
        &self,
        caller_epoch: u64,
        after_seq: Option<i64>,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::AttachAfter {
                caller_epoch,
                after_seq,
                echo_user_messages,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn attach_from(
        &self,
        cursor: LogCursor,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::AttachFrom {
                cursor,
                echo_user_messages,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn rewind(
        &self,
        cutoff: i64,
        live: Option<(Arc<dyn AgentDriver>, usize)>,
        waiting: Vec<String>,
    ) -> Result<RewindOutcome> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::Rewind {
                cutoff,
                live,
                waiting,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    /// The open turn's start, if one was open when the cut went out; `None` when the actor is
    /// gone and never cut.
    pub(crate) async fn cut(
        &self,
        driver: Arc<dyn AgentDriver>,
        how: Halt,
        on_cut: Option<OnCut>,
    ) -> Option<Result<Option<f64>>> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::Cut {
                driver,
                how,
                on_cut,
                reply,
            })
            .ok()?;
        reply_rx.await.ok()
    }

    pub(crate) async fn note_cut(&self, by: CutBy) {
        let (reply, reply_rx) = oneshot::channel();
        let noted = self.control.send(Control::NoteCut { by, reply });
        if noted.is_ok() {
            let _ = reply_rx.await;
        }
    }

    pub(crate) async fn stop_is_landing(&self) -> bool {
        let (reply, reply_rx) = oneshot::channel();
        let asked = self.control.send(Control::StopIsLanding { reply });
        asked.is_ok() && reply_rx.await.unwrap_or(false)
    }

    pub(crate) async fn last_cut(&self) -> Option<CutBy> {
        let (reply, reply_rx) = oneshot::channel();
        self.control.send(Control::LastCut { reply }).ok()?;
        reply_rx.await.ok().flatten()
    }

    pub(crate) async fn restore_after_failed_relaunch(
        &self,
        cutoff: i64,
        removed: Vec<StoredEvent>,
        removed_stops: Vec<SessionStop>,
    ) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::RestoreAfterFailedRelaunch {
                cutoff,
                removed,
                removed_stops,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn record_stop(&self, driver: Arc<dyn AgentDriver>) {
        let (reply, reply_rx) = oneshot::channel();
        if self
            .control
            .send(Control::RecordStop { driver, reply })
            .is_ok()
        {
            let _ = reply_rx.await;
        }
    }

    pub(crate) async fn launched(
        &self,
        driver: Weak<dyn AgentDriver>,
        workflow: WorkflowChannel,
    ) -> Result<LaunchId> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::Launched {
                driver,
                workflow,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) fn refresh_context(&self) {
        let _ = self.control.send(Control::RefreshContext);
    }

    pub(crate) async fn keep_streams_across_exit(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::KeepStreamsAcrossExit { reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn settle_arrivals(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::SettleArrivals { reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn save_reply(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::SaveReply { reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn settle_on_detach(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::SettleOnDetach { reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn end_kept_streams(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::EndKeptStreams { reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn reserve_user_turn(
        &self,
        client_message_id: String,
        answers: Option<Answers>,
        author: Option<ClientRef>,
        replay: bool,
    ) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::ReserveUserTurn {
                client_message_id,
                answers,
                author,
                replay,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    /// Fire-and-forget: a release is advisory, and the caller has no state
    /// worth blocking on (R5 — the TTL is the backstop if this is lost).
    pub(crate) async fn release_user_turn(&self, client_message_id: String) {
        let _ = self
            .control
            .send(Control::ReleaseUserTurn { client_message_id });
    }

    pub(crate) async fn took_in(&self, client_message_id: String) -> Result<bool> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::TookIn {
                client_message_id,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn list_turns(
        &self,
        cursor: LogCursor,
        limit: u32,
        caller: Option<String>,
        open: Vec<String>,
    ) -> Result<SessionTurns> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::ListTurns {
                cursor,
                limit,
                caller,
                open,
                reply,
            })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())?
    }

    pub(crate) async fn rev_state(&self, caller: Option<String>) -> Result<ActorRevState> {
        let (reply, reply_rx) = oneshot::channel();
        self.control
            .send(Control::RevState { caller, reply })
            .map_err(|_| actor_gone())?;
        reply_rx.await.map_err(|_| actor_gone())
    }

    pub(crate) async fn retire(&self) -> bool {
        let (reply, reply_rx) = oneshot::channel();
        if self.control.send(Control::Retire { reply }).is_err() {
            return true;
        }
        reply_rx.await.unwrap_or(true)
    }
}

fn actor_gone() -> CoreError {
    CoreError::Io(std::io::Error::other("session actor is no longer running"))
}

pub(crate) const ACTOR_IDLE: Duration = Duration::from_secs(60);
// WHY: measured, new text saved every 2 s costs 30 writes and 385 KB a minute of streaming, and a write
// per token 4,500 and 27 MB. A killed server loses at most this much of a reply.
const REPLY_SAVED_EVERY: Duration = Duration::from_secs(2);

#[expect(clippy::too_many_arguments)]
pub(crate) fn spawn(
    session_id: String,
    db: Arc<Db>,
    events: broadcast::Sender<RuntimeEvent>,
    attribution: Option<Arc<DocAttribution>>,
    server_stopping: Arc<AtomicBool>,
    reaper: mpsc::UnboundedSender<String>,
    glances: Glances,
    sent_docs: SentDocs,
) -> ActorHandle {
    let (tx, ingress_rx) = mpsc::channel(INGRESS_CAPACITY);
    let ingress = Ingress { tx, from: None };
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let ingress_sender = ingress.clone();
    tokio::spawn(async move {
        let state = ActorState::new(
            session_id,
            db,
            events,
            attribution,
            server_stopping,
            ingress_sender,
            reaper,
            glances,
            sent_docs,
        )
        .await;
        state.publish_glance();
        run(state, ingress_rx, control_rx).await;
    });
    ActorHandle {
        ingress,
        control: control_tx,
    }
}

async fn run(
    mut state: ActorState,
    mut ingress_rx: mpsc::Receiver<Arrival>,
    mut control_rx: mpsc::UnboundedReceiver<Control>,
) {
    let mut last_use = tokio::time::Instant::now();
    loop {
        let expiry = state.next_expiry();
        let expiring = !state.reservations.is_empty() || state.cut_short.is_some();
        let save_due = state.in_flight.save_due;
        tokio::select! {
            biased;
            ctrl = control_rx.recv() => {
                // A revision poll is answered from the row once the actor is gone, so it keeps none alive.
                if !matches!(ctrl, Some(Control::RevState { .. } | Control::Retire { .. })) {
                    last_use = tokio::time::Instant::now();
                }
                match ctrl {
                    Some(Control::Attach { echo_user_messages, reply }) => {
                        let _ = reply.send(state.attach(echo_user_messages).await);
                    }
                    Some(Control::LogAfter { caller_epoch, after_seq, reply }) => {
                        let _ = reply.send(state.log_after(caller_epoch, after_seq).await);
                    }
                    Some(Control::AttachAfter { caller_epoch, after_seq, echo_user_messages, reply }) => {
                        let _ = reply.send(state.attach_after(caller_epoch, after_seq, echo_user_messages).await);
                    }
                    Some(Control::AttachFrom { cursor, echo_user_messages, reply }) => {
                        let _ = reply.send(state.attach_from(cursor, echo_user_messages).await);
                    }
                    Some(Control::Rewind { cutoff, live, waiting, reply }) => {
                        let _ = reply.send(state.rewind(cutoff, live, waiting, &mut ingress_rx).await);
                    }
                    Some(Control::RestoreAfterFailedRelaunch { cutoff, removed, removed_stops, reply }) => {
                        let _ = reply.send(state.restore_after_failed_relaunch(cutoff, removed, removed_stops).await);
                    }
                    Some(Control::RecordStop { driver, reply }) => {
                        state.record_stop(driver.as_ref(), false).await;
                        let _ = reply.send(());
                    }
                    Some(Control::Cut { driver, how, on_cut, reply }) => {
                        let _ = reply.send(state.cut(driver.as_ref(), how, on_cut).await);
                    }
                    Some(Control::NoteCut { by, reply }) => {
                        state.note_cut(by);
                        let _ = reply.send(());
                    }
                    Some(Control::StopIsLanding { reply }) => {
                        let _ = reply.send(state.in_turn && state.cut_by.is_some_and(CutBy::is_stop));
                    }
                    Some(Control::LastCut { reply }) => {
                        let _ = reply.send(state.last_cut);
                    }
                    Some(Control::Launched { driver, workflow, reply }) => {
                        state.echo_is_read = driver.upgrade().is_some_and(|d| !d.tells_reads());
                        let launch = state.meter(|meter, _| meter.launched(driver)).await;
                        state.publish_glance();
                        state.set_workflow(workflow);
                        let _ = reply.send(launch);
                    }
                    Some(Control::RefreshContext) => {
                        state.meter(|meter, seq| meter.measure_anew(seq - 1)).await;
                        state.publish_glance();
                    }
                    Some(Control::SettleArrivals { reply }) => {
                        state.settle_arrivals(&mut ingress_rx).await;
                        let _ = reply.send(());
                    }
                    Some(Control::SaveReply { reply }) => {
                        state.settle_arrivals(&mut ingress_rx).await;
                        state.save_reply_piece().await;
                        let _ = reply.send(());
                    }
                    Some(Control::KeepStreamsAcrossExit { reply }) => {
                        state.keep_streams = true;
                        let _ = reply.send(());
                    }
                    Some(Control::SettleOnDetach { reply }) => {
                        state.settle_on_detach = true;
                        let _ = reply.send(());
                    }
                    Some(Control::EndKeptStreams { reply }) => {
                        state.end_kept_streams().await;
                        let _ = reply.send(());
                    }
                    Some(Control::ReserveUserTurn { client_message_id, answers, author, replay, reply }) => {
                        let _ = reply.send(state.reserve(client_message_id, answers, author, replay));
                    }
                    Some(Control::ReleaseUserTurn { client_message_id }) => {
                        state.release_reservation(&client_message_id);
                    }
                    Some(Control::TookIn { client_message_id, reply }) => {
                        let _ = reply.send(state.took_in(&client_message_id));
                    }
                    Some(Control::ListTurns { cursor, limit, caller, open, reply }) => {
                        let _ = reply.send(state.list_turns(cursor, limit, caller, open).await);
                    }
                    Some(Control::RevState { caller, reply }) => {
                        let _ = reply.send(state.rev_state(caller.as_deref()));
                    }
                    Some(Control::Retire { reply }) => {
                        if state.idle(&ingress_rx) && state.save_snapshot().await {
                            let _ = reply.send(true);
                            break;
                        }
                        let _ = reply.send(false);
                    }
                    None => break,
                }
            }
            answer = state.context.reply(), if state.context.asking() => {
                state.context_answered(answer).await;
            }
            () = tokio::time::sleep_until(save_due.unwrap_or(last_use)), if save_due.is_some() => {
                state.save_reply_piece().await;
            }
            arrival = ingress_rx.recv() => {
                last_use = tokio::time::Instant::now();
                match arrival {
                    Some(Arrival { event, from }) => state.handle_event(event, from).await,
                    None => break,
                }
            }
            _ = tokio::time::sleep_until(expiry), if expiring => {
                state.expire_reservations();
                state.expire_cut_short();
            }
            _ = tokio::time::sleep_until(last_use + ACTOR_IDLE) => {
                last_use = tokio::time::Instant::now();
                if state.idle(&ingress_rx) {
                    let _ = state.reaper.send(state.session_id.clone());
                }
            }
        }
    }
}

struct ActorState {
    session_id: String,
    workstream_id: String,
    db: Arc<Db>,
    events: broadcast::Sender<RuntimeEvent>,
    ingress_sender: Ingress,
    seq: i64,
    epoch: u64,
    ordinal: u64,
    next_attach_id: u64,
    attachments: HashMap<u64, LiveAttachment>,
    workflow: Option<WorkflowChannel>,
    rev: u64,
    reset_rev: u64,
    /// The rev every unattributed commit counts as; raised by a reset (R4).
    foreign_floor: u64,
    rev_by_author: HashMap<String, u64>,
    in_turn: bool,
    /// When the open turn began; an attach hands it on, so a reloaded view shows the turn.
    turn_since: Option<f64>,
    turn_author: Option<ClientRef>,
    /// A message that arrived mid-turn, and its author; opens the next turn on its first item.
    next_turn: Option<Option<ClientRef>>,
    unopened: Option<Unopened>,
    cut_by: Option<CutBy>,
    last_cut: Option<CutBy>,
    cut_short: Option<CutShort>,
    /// Rows visible since the last announced revision; flushed onto it.
    riders: Vec<RevisedTurn>,
    reservations: HashMap<String, Reservation>,
    /// Authors of reservations that lapsed unechoed: a steer can wait behind a long tool.
    lapsed: VecDeque<(String, Option<ClientRef>)>,
    echoed: VecDeque<String>,
    echo_is_read: bool,
    attribution: Option<Arc<DocAttribution>>,
    /// Write tool id → its paths, until the result says whether it landed.
    pending_writes: HashMap<String, Vec<String>>,
    open_asks: HashSet<String>,
    /// The main-thread text block streamed so far and not yet stored.
    in_flight: InFlightText,
    // WHY: a harness writes on until the rewind reaches it, and those words are of the turn that is gone.
    rewound_mid_turn: bool,
    compacting: bool,
    /// The next detach is a server relaunch: its exit would end every client's stream.
    keep_streams: bool,
    /// A detach was kept from the streams, which now wait on the relaunch.
    streams_kept: bool,
    /// The next detach relaunches nothing, so its row must stop claiming a live harness.
    settle_on_detach: bool,
    server_stopping: Arc<AtomicBool>,
    reaper: mpsc::UnboundedSender<String>,
    glance: GlanceFold,
    context: ContextMeter,
    glances: Glances,
    sent_docs: SentDocs,
}

/// The glance folded over the whole log; an unreadable log folds as empty.
async fn read_glance(db: &Arc<Db>, session_id: &str) -> GlanceFold {
    let (db, sid) = (db.clone(), session_id.to_string());
    blocking(move || {
        let harness = db.get_session(&sid)?.map(|session| session.harness);
        let log = db.session_log(&sid)?;
        Ok(GlanceFold::from_log(
            harness,
            log.iter().map(|entry| &entry.event),
        ))
    })
    .await
    .unwrap_or_default()
}

/// What a retired actor's successor needs to judge sends the way it would have.
#[derive(serde::Serialize, serde::Deserialize)]
struct RevSnapshot {
    rev: u64,
    epoch: u64,
    foreign_floor: u64,
    rev_by_author: HashMap<String, u64>,
}

#[derive(Default)]
struct InFlightText {
    text: String,
    author: Option<ClientRef>,
    saved: usize,
    save_due: Option<tokio::time::Instant>,
}

impl ActorState {
    // The actor's wiring, as `spawn` hands it on.
    #[expect(clippy::too_many_arguments)]
    async fn new(
        session_id: String,
        db: Arc<Db>,
        events: broadcast::Sender<RuntimeEvent>,
        attribution: Option<Arc<DocAttribution>>,
        server_stopping: Arc<AtomicBool>,
        ingress_sender: Ingress,
        reaper: mpsc::UnboundedSender<String>,
        glances: Glances,
        sent_docs: SentDocs,
    ) -> Self {
        let glance = read_glance(&db, &session_id).await;
        let sid = session_id.clone();
        let handle = db.clone();
        let read = blocking(move || {
            let seq = handle.next_session_seq(&sid)?;
            let workstream_id = handle
                .get_session(&sid)?
                .map(|s| s.workstream_id)
                .unwrap_or_default();
            let (rev, reset_rev) = handle.session_rev(&sid)?;
            let snapshot = handle.session_actor_state(&sid)?;
            let context = handle.session_context(&sid)?;
            Ok((seq, workstream_id, rev, reset_rev, snapshot, context))
        })
        .await;
        let (seq, workstream_id, rev, reset_rev, snapshot, context) =
            read.unwrap_or((0, String::new(), 0, 0, None, None));
        let snapshot = snapshot
            .and_then(|json| serde_json::from_str::<RevSnapshot>(&json).ok())
            .filter(|snapshot| snapshot.rev == rev)
            .unwrap_or(RevSnapshot {
                rev,
                epoch: 0,
                foreign_floor: rev,
                rev_by_author: HashMap::new(),
            });
        Self {
            session_id,
            workstream_id,
            db,
            events,
            ingress_sender,
            seq,
            epoch: snapshot.epoch,
            ordinal: 0,
            next_attach_id: 0,
            attachments: HashMap::new(),
            workflow: None,
            rev,
            reset_rev,
            foreign_floor: snapshot.foreign_floor,
            rev_by_author: snapshot.rev_by_author,
            in_turn: false,
            turn_since: None,
            turn_author: None,
            next_turn: None,
            unopened: None,
            cut_by: None,
            last_cut: None,
            cut_short: None,
            riders: Vec::new(),
            reservations: HashMap::new(),
            lapsed: VecDeque::new(),
            echoed: VecDeque::new(),
            echo_is_read: false,
            attribution,
            pending_writes: HashMap::new(),
            open_asks: HashSet::new(),
            in_flight: InFlightText::default(),
            rewound_mid_turn: false,
            compacting: false,
            keep_streams: false,
            streams_kept: false,
            settle_on_detach: false,
            server_stopping,
            reaper,
            glance,
            context: ContextMeter::holding(context),
            glances,
            sent_docs,
        }
    }

    fn idle(&mut self, ingress: &mpsc::Receiver<Arrival>) -> bool {
        self.attachments
            .retain(|_, attachment| !attachment.detached());
        let workflow_done = self.workflow.as_ref().is_none_or(|workflow| {
            workflow
                .workflows
                .try_lock()
                .is_ok_and(|w| !w.is_armed() && w.runs.is_empty())
        });
        // The handle's, its own, and its workflow pump's; any other is a relay still feeding it.
        let own_senders = 2 + usize::from(self.workflow.is_some());
        self.attachments.is_empty()
            && self.reservations.is_empty()
            && self.lapsed.is_empty()
            && workflow_done
            && self.pending_writes.is_empty()
            && !self.in_turn
            && !self.keep_streams
            && !self.streams_kept
            && ingress.is_empty()
            && ingress.sender_strong_count() <= own_senders
    }

    async fn save_snapshot(&self) -> bool {
        let snapshot = RevSnapshot {
            rev: self.rev,
            epoch: self.epoch,
            foreign_floor: self.foreign_floor,
            rev_by_author: self.rev_by_author.clone(),
        };
        let Ok(json) = serde_json::to_string(&snapshot) else {
            return false;
        };
        let (db, sid) = (self.db.clone(), self.session_id.clone());
        match blocking(move || db.set_session_actor_state(&sid, &json)).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("session {}: its actor stays: {e}", self.session_id);
                false
            }
        }
    }

    async fn attach(&mut self, echo_user_messages: bool) -> Result<SessionAttachment> {
        let sid = self.session_id.clone();
        let db = self.db.clone();
        let replay = blocking(move || db.session_log(&sid)).await?;

        let (mut attachment, live) = LiveAttachment::new(echo_user_messages);
        self.seed_in_flight(&mut attachment);
        let id = self.next_attach_id;
        self.next_attach_id += 1;
        self.attachments.insert(id, attachment);

        Ok(SessionAttachment {
            replay,
            live,
            rev: self.rev,
            turn_started_at: self.turn_started_at().filter(|_| self.runs_turn()),
        })
    }

    async fn log_after(
        &mut self,
        caller_epoch: u64,
        after_seq: Option<i64>,
    ) -> Result<Vec<SessionLogEntry>> {
        if caller_epoch != self.epoch {
            return Err(CoreError::SessionEpochAdvanced {
                session_id: self.session_id.clone(),
                epoch: self.epoch,
            });
        }
        let sid = self.session_id.clone();
        let db = self.db.clone();
        blocking(move || db.session_log_after(&sid, after_seq)).await
    }

    /// The catch-up read and the new attachment in one actor turn: as two
    /// messages, events persisted between them reached neither.
    async fn attach_after(
        &mut self,
        caller_epoch: u64,
        after_seq: Option<i64>,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let replay = self.log_after(caller_epoch, after_seq).await?;
        // The lagged reader still holds its open block; a seed would repeat it.
        Ok(self.register_after(replay, after_seq, echo_user_messages, false))
    }

    /// A client's own cursor, not a caller epoch: the check is the row's
    /// `(seq, created_at)` still matching what the client folded, so a
    /// rewind that reused the seq is caught but a failed relaunch (which
    /// restores the original timestamp) is not a false positive.
    async fn verify_cursor(&self, cursor: LogCursor) -> Result<Option<i64>> {
        match cursor {
            LogCursor::Empty => Ok(None),
            LogCursor::After { seq, created_at } => {
                self.verify_row(seq, created_at).await?;
                Ok(Some(seq))
            }
            // A read-back form names no row to resume after, so the caller reads the log again.
            LogCursor::Tail | LogCursor::Before { .. } => Err(CoreError::SessionEpochAdvanced {
                session_id: self.session_id.clone(),
                epoch: self.epoch,
            }),
        }
    }

    async fn verify_row(&self, seq: i64, created_at: f64) -> Result<()> {
        let (sid, db) = (self.session_id.clone(), self.db.clone());
        let held = blocking(move || db.session_event_created_at(&sid, seq)).await?;
        if held != Some(created_at) {
            return Err(CoreError::SessionEpochAdvanced {
                session_id: self.session_id.clone(),
                epoch: self.epoch,
            });
        }
        Ok(())
    }

    async fn attach_from(
        &mut self,
        cursor: LogCursor,
        echo_user_messages: bool,
    ) -> Result<SessionAttachment> {
        let after_seq = self.verify_cursor(cursor).await?;
        let (sid, db) = (self.session_id.clone(), self.db.clone());
        let replay = blocking(move || db.session_log_after(&sid, after_seq)).await?;
        Ok(self.register_after(replay, after_seq, echo_user_messages, true))
    }

    /// The tail `attach_after` and `attach_from` share: register a new
    /// attachment that resumes exactly where its replay ends.
    fn register_after(
        &mut self,
        replay: Vec<SessionLogEntry>,
        after_seq: Option<i64>,
        echo_user_messages: bool,
        seed: bool,
    ) -> SessionAttachment {
        let resume_seq = replay.last().map(|entry| entry.seq).or(after_seq);
        let (mut attachment, live) = LiveAttachment::resuming_after(resume_seq, echo_user_messages);
        if seed {
            self.seed_in_flight(&mut attachment);
        }
        let id = self.next_attach_id;
        self.next_attach_id += 1;
        self.attachments.insert(id, attachment);
        SessionAttachment {
            replay,
            live,
            rev: self.rev,
            turn_started_at: self.turn_started_at().filter(|_| self.runs_turn()),
        }
    }

    fn set_workflow(&mut self, workflow: WorkflowChannel) {
        workflow_bridge::spawn_workflow_ingress_pump(&workflow, self.ingress_sender.clone());
        self.workflow = Some(workflow);
    }

    async fn rewind(
        &mut self,
        cutoff: i64,
        live: Option<(Arc<dyn AgentDriver>, usize)>,
        waiting: Vec<String>,
        arrivals: &mut mpsc::Receiver<Arrival>,
    ) -> Result<RewindOutcome> {
        let mut reached = None;
        if let Some((driver, ordinal)) = &live {
            // WHY: `asked_rewinds` takes a later relaunch row for another server's.
            self.settle_arrivals(arrivals).await;
            // WHY: a crash between the harness's cut and the log's is finished at the next start.
            let (db, sid, unread) = (self.db.clone(), self.session_id.clone(), waiting.clone());
            blocking(move || db.ask_rewind(&sid, cutoff, &unread)).await?;
            match driver.rewind_to_ordinal(*ordinal).await {
                Ok(rewound) => reached = Some(rewound),
                Err(e) if !waiting.is_empty() => {
                    let (db, sid) = (self.db.clone(), self.session_id.clone());
                    blocking(move || db.drop_asked_rewind(&sid)).await?;
                    return Err(e);
                }
                Err(e) => {
                    tracing::info!(
                        "session {}: not rewound in place ({e}); its next launch cuts it",
                        self.session_id
                    );
                }
            }
        }
        let live_rewound = reached == Some(LiveRewind::Done);
        let state = match &live {
            Some(_) => SessionState::Running,
            None => SessionState::Idle,
        };

        self.settle_arrivals(arrivals).await;
        // WHY: a harness that did not rewind is killed next, and what it says until then is of the old chat.
        let mid_turn = self.runs_turn()
            || !self.in_flight.text.is_empty()
            || (live.as_ref()).is_some_and(|(driver, _)| {
                !live_rewound || driver.has_silent_turn(self.unopened.is_some())
            });
        let sid = self.session_id.clone();
        let db = self.db.clone();
        let Rewind {
            removed,
            stops,
            boundary,
            applied,
        } = blocking(move || cut_log(&db, &sid, cutoff, &waiting, live_rewound, state)).await?;
        let taken_back = match &boundary {
            SessionEvent::Rewound { taken_back, .. } => taken_back.clone(),
            _ => Vec::new(),
        };

        if let Some(workflow) = &self.workflow {
            let workflows = workflow.workflows.clone();
            let _ = tokio::task::spawn_blocking(move || {
                workflows.blocking_lock().runs.retain_armed_below(cutoff);
            })
            .await;
        }

        self.epoch += 1;
        self.seq = cutoff + 1;
        self.ordinal += 1;
        let created_at = applied.created_at();
        let rev = match applied {
            ApplySessionEventOutcome::Applied { rev: Some(rev), .. } => rev,
            _ => self.bump_reset_rev().await,
        };
        let delivery = SessionDelivery {
            epoch: self.epoch,
            delivery_ordinal: self.ordinal,
            persisted_seq: Some(cutoff),
            created_at: Some(created_at),
            rev,
            author: None,
            event: boundary,
        };
        self.attachments.retain(|_, attachment| {
            attachment.deliver(delivery.clone());
            !attachment.detached()
        });
        self.reset(rev);

        self.rewound_mid_turn |= mid_turn;
        let before = self.take_breakdown().await;
        self.context.rewound(before, live_rewound, self.seq - 1);
        self.reseed_glance().await;
        Ok(RewindOutcome {
            live: reached,
            epoch: self.epoch,
            restart_seq: self.seq,
            removed_stops: stops,
            taken_back,
            removed,
        })
    }

    async fn restore_after_failed_relaunch(
        &mut self,
        cutoff: i64,
        removed: Vec<StoredEvent>,
        removed_stops: Vec<SessionStop>,
    ) -> Result<()> {
        let (sid, db) = (self.session_id.clone(), self.db.clone());
        self.seq = cutoff + removed.len() as i64;
        let rev = blocking(move || db.undo_rewind(&sid, cutoff, &removed, &removed_stops)).await?;
        self.reset(rev);
        if let Some(measured) = self.context.restore() {
            self.store_breakdown(measured).await;
        }
        self.reseed_glance().await;
        Ok(())
    }

    /// `open` names the asks a live harness waits on; a tail page carries those older than it.
    async fn list_turns(
        &mut self,
        cursor: LogCursor,
        limit: u32,
        caller: Option<String>,
        open: Vec<String>,
    ) -> Result<SessionTurns> {
        let from = match cursor {
            LogCursor::Tail => PageFrom::Before(None),
            LogCursor::Before { seq, created_at } => {
                self.verify_row(seq, created_at).await?;
                PageFrom::Before(Some(seq))
            }
            forward => PageFrom::After(self.verify_cursor(forward).await?),
        };
        let (sid, db) = (self.session_id.clone(), self.db.clone());
        let limit = limit.clamp(1, TURNS_PAGE_MAX);
        let (asks, page) = blocking(move || {
            let (asks, ask_bytes) = db.session_open_asks(&sid, &open)?;
            // The asks share the page's budget; the page still holds its newest row.
            let budget = TURNS_PAGE_MAX_BYTES.saturating_sub(ask_bytes);
            Ok((asks, db.session_log_page(&sid, from, limit, budget)?))
        })
        .await?;
        // An empty page back holds nothing older, so its end is the log's start.
        let unmoved = match from {
            PageFrom::After(_) => cursor,
            PageFrom::Before(_) => LogCursor::Empty,
        };
        Ok(SessionTurns {
            entries: page.entries,
            next_cursor: page
                .last
                .map_or(unmoved, |(seq, created_at)| LogCursor::After {
                    seq,
                    created_at,
                }),
            remaining: page.remaining,
            rev: self.rev,
            reset_rev: self.reset_rev,
            working: self.in_turn,
            in_flight: self.pullable_in_flight(caller.as_deref()) as u32,
            open_asks: page.earlier.map_or_else(Vec::new, |(first, _)| {
                asks.into_iter().filter(|ask| ask.seq < first).collect()
            }),
            prev_cursor: page
                .earlier
                .map(|(seq, created_at)| LogCursor::Before { seq, created_at }),
            open_request_ids: None,
        })
    }

    /// Bumps `sessions.rev`/`reset_rev` directly when the boundary row itself
    /// didn't, so a reset still reaches watchers.
    async fn bump_reset_rev(&self) -> u64 {
        let sid = self.session_id.clone();
        let db = self.db.clone();
        match blocking(move || db.bump_session_reset(&sid)).await {
            Ok(rev) => rev,
            Err(err) => {
                tracing::warn!(
                    "session {}: failed to bump rev for a reset: {err}",
                    self.session_id
                );
                self.rev
            }
        }
    }

    fn rev_state(&self, caller: Option<&str>) -> ActorRevState {
        ActorRevState {
            rev: self.rev,
            reset_rev: self.reset_rev,
            working: self.in_turn,
            in_flight: self.pullable_in_flight(caller) as u32,
        }
    }

    /// The relaunch failed: a kept exit is delivered after all, or a pending one is not kept.
    async fn end_kept_streams(&mut self) {
        if std::mem::take(&mut self.keep_streams) || !std::mem::take(&mut self.streams_kept) {
            return;
        }
        let exited = SessionEvent::Exited {
            outcome: ExitOutcome::Detached,
            code: None,
            stderr_tail: String::new(),
        };
        self.handle_event(exited, None).await;
    }

    async fn settle_arrivals(&mut self, arrivals: &mut mpsc::Receiver<Arrival>) {
        while let Ok(Arrival { event, from }) = arrivals.try_recv() {
            self.handle_event(event, from).await;
        }
    }

    async fn handle_event(&mut self, event: SessionEvent, from: Option<LaunchId>) {
        self.rewound_mid_turn &= !ends_or_starts(&event);
        if self.rewound_mid_turn && speaks(&event) {
            return;
        }
        let ended = matches!(event, SessionEvent::Exited { .. });
        if ended && self.server_stopping.load(Ordering::SeqCst) {
            // WHY: the database may close before the last exit lands, and the next start settles what is saved.
            self.save_reply_piece().await;
        } else if ended && !self.in_flight.text.is_empty() {
            let cut = SessionEvent::AssistantText {
                text: self.in_flight.text.clone(),
                parent_id: None,
                injected: false,
                auth_required: false,
            };
            self.take_event(cut, from).await;
        }
        self.take_event(event, from).await;
    }

    async fn take_event(&mut self, event: SessionEvent, from: Option<LaunchId>) {
        let forgotten = self.glance.apply(&event) == ContextFate::Forgotten;
        self.meter(|meter, seq| {
            if forgotten {
                meter.forget();
            }
            meter.heard(&event, from, seq);
        })
        .await;
        self.handle_event_inner(event).await;
        self.publish_glance();
    }

    async fn meter<T>(&mut self, step: impl FnOnce(&mut ContextMeter, i64) -> T) -> T {
        let held = self.context.held().is_some();
        let out = step(&mut self.context, self.seq);
        if held && self.context.held().is_none() {
            self.take_breakdown().await;
        }
        out
    }

    async fn context_answered(&mut self, answer: Option<ContextBreakdown>) {
        let measured = (self.meter(|meter, seq| meter.settle(answer, seq - 1))).await;
        let answered = measured.is_some();
        if let Some(measured) = measured {
            self.store_breakdown(measured).await;
        }
        self.announce_glance(answered);
    }

    async fn store_breakdown(&self, measured: MeasuredContext) {
        let (db, sid) = (self.db.clone(), self.session_id.clone());
        if let Err(e) = blocking(move || db.set_measured_context(&sid, &measured)).await {
            tracing::warn!("session {}: its context was not kept: {e}", self.session_id);
        }
    }

    async fn take_breakdown(&self) -> Option<MeasuredContext> {
        let (db, sid) = (self.db.clone(), self.session_id.clone());
        blocking(move || db.take_measured_context(&sid))
            .await
            .inspect_err(|e| {
                tracing::warn!("session {}: its old context stays: {e}", self.session_id)
            })
            .ok()
            .flatten()
    }

    /// Stores the glance and announces it when it changed.
    fn publish_glance(&self) {
        self.announce_glance(false);
    }

    fn announce_glance(&self, unchanged_too: bool) {
        let glance = self
            .glance
            .glance(self.turn_started_at(), self.context.held());
        let changed = {
            let mut glances = self
                .glances
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let held = glances.insert(self.session_id.clone(), glance.clone());
            // WHY: a count alone waits for the next change, so counting adds no events.
            held.is_none_or(|held| {
                hyprlayer_models::SessionGlance {
                    actions: glance.actions.clone(),
                    ..held
                } != glance
            })
        };
        if changed || unchanged_too {
            let _ = self.events.send(RuntimeEvent::SessionGlance {
                session_id: self.session_id.clone(),
                workstream_id: self.workstream_id.clone(),
                glance,
            });
        }
    }

    /// After the log was cut or restored.
    async fn reseed_glance(&mut self) {
        self.glance = read_glance(&self.db, &self.session_id).await;
        self.publish_glance();
    }

    async fn handle_event_inner(&mut self, mut event: SessionEvent) {
        self.ordinal += 1;
        let ordinal = self.ordinal;

        if let SessionEvent::ToolResult {
            tool_use_id,
            content,
            ..
        } = &event
            && let Some(launch) = crate::claude::workflow::workflow_launch_from_result(content)
            && let Some(workflow) = &self.workflow
        {
            workflow_bridge::arm_workflow_run(
                workflow,
                launch,
                tool_use_id.clone(),
                self.seq,
                Default::default(),
                Default::default(),
            )
            .await;
        }
        self.track_writes(&event);

        // The log never holds a mode, so the row keeps the one a relaunch must ask for.
        if let SessionEvent::PermissionModeChanged { mode } = &event {
            let (db, sid, mode) = (self.db.clone(), self.session_id.clone(), *mode);
            match blocking(move || db.record_reported_permission_mode(&sid, mode)).await {
                // Claude acks a switch to Auto with the stage's mode; the session is still on Auto.
                Ok(false) => return,
                Ok(true) => {}
                Err(e) => tracing::warn!(
                    "session {}: its mode change was not recorded: {e}",
                    self.session_id
                ),
            }
        }
        let unreportable_exit =
            matches!(&event, SessionEvent::Exited { outcome, .. } if !outcome.is_reportable());
        // Modes are live state: a replayed one would be stale, and an older app
        // cannot decode the row. So is a relaunch's notice, sent ahead of the turn that
        // waits on it: stored, it would read as an exit that dropped that turn's message.
        let ephemeral = matches!(
            event,
            SessionEvent::PartialText { .. }
                | SessionEvent::Compacting { .. }
                | SessionEvent::PermissionModeChanged { .. }
                | SessionEvent::PlanModeChanged { .. }
                | SessionEvent::Relaunched {
                    reason: Some(_),
                    ..
                }
        ) || unreportable_exit;
        if let SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            ..
        } = &event
            && ["cancelled", WITHDRAWN].contains(&state.as_str())
        {
            self.release_reservation(command_uuid);
        }
        let suppress_live = matches!(event, SessionEvent::UserMessage { .. });
        let exited = matches!(event, SessionEvent::Exited { .. });
        let kept_streams = exited && std::mem::take(&mut self.keep_streams) && unreportable_exit;
        self.streams_kept = kept_streams;
        let settle = exited && std::mem::take(&mut self.settle_on_detach) && unreportable_exit;
        log_lifecycle(&self.session_id, &event);

        // Nothing is persisted for a detach, so the row mutation that clears
        // the pid never runs: the next start would report a live orphan.
        if unreportable_exit {
            let db = self.db.clone();
            let sid = self.session_id.clone();
            // The server's own stop keeps the row: the next start reads it to wake the session.
            let cut_off_by_stop = self.server_stopping.load(Ordering::SeqCst);
            let written = blocking(move || {
                if !cut_off_by_stop {
                    db.clear_orphans_for(&sid)?;
                }
                if settle {
                    db.settle_session(&sid)?;
                }
                Ok(())
            })
            .await;
            if let Err(e) = written {
                tracing::warn!(
                    "session {}: its detach was not recorded: {e}",
                    self.session_id
                );
            }
        }

        let replayed = matches!(&event, SessionEvent::UserMessage { client_message_id: Some(id), .. }
            if self.reservations.get(id).is_some_and(|r| r.replay));
        let ephemeral = ephemeral || replayed;
        let was_working = self.in_turn;
        let author = self.author_for(&event);
        if let SessionEvent::UserMessage {
            author: stamped,
            attachments,
            text,
            client_message_id,
            ..
        } = &mut event
        {
            *stamped = author.clone();
            if attachments.is_empty() {
                *attachments =
                    self.sent_docs
                        .take(&self.session_id, client_message_id.as_deref(), text);
            }
        }
        if let SessionEvent::TurnDone {
            turn_status,
            cut_by,
            ..
        } = &mut event
        {
            let status = turn_status.as_deref().map(TurnStatus::parse);
            *cut_by = self
                .cut_by
                .filter(|_| status == Some(TurnStatus::Interrupted));
        }
        let resumed = self.settles_last_ask(&event);
        let turn_kind = event.turn_kind();
        let sent_now = matches!(
            event,
            SessionEvent::TurnDone {
                cut_by: Some(CutBy::SendNow),
                ..
            }
        ) && self.in_turn;
        let closes_turn = exited || (matches!(event, SessionEvent::TurnDone { .. }) && !sent_now);
        let announce_close =
            closes_turn && (self.in_turn || exited && !self.reservations.is_empty());
        let closed_turn = closes_turn.then(|| self.turn_started_at()).flatten();
        if closes_turn {
            // Ahead of the persist, whose early return below must not leave the turn open.
            self.close_turn(exited);
        }
        if sent_now {
            self.cut_by = None;
            self.cut_short = Some(CutShort {
                at: tokio::time::Instant::now(),
                on_cut: None,
            });
        }

        let (persisted_seq, created_at, committed_rev) = if ephemeral {
            (None, None, None)
        } else {
            let seq = self.seq;
            let kind = event.kind();
            let payload = match encode_raw_event(&event) {
                Ok(payload) => payload,
                Err(err) => {
                    tracing::warn!(
                        "session {}: failed to encode {kind} event at seq {seq}: {err}",
                        self.session_id
                    );
                    self.announce_working_if_flipped(was_working);
                    return;
                }
            };
            let mut mutation = row_mutation_for(&event);
            if resumed {
                mutation.state = FieldOp::Set(SessionState::Running);
            }
            if let SessionEvent::UserMessage {
                client_message_id: Some(id),
                ..
            } = &event
                && self.echo_is_read
            {
                mutation.reads = Some(HeldRelease::NonLetter(id.clone()));
            }
            let db = self.db.clone();
            let session_id = self.session_id.clone();
            let outcome = blocking(move || {
                db.apply_session_event(&session_id, seq, kind, &payload, mutation)
            })
            .await;
            match outcome {
                Ok(ApplySessionEventOutcome::Applied { rev, created_at }) => {
                    self.seq = seq + 1;
                    (Some(seq), Some(created_at), rev)
                }
                Ok(ApplySessionEventOutcome::AlreadyApplied { created_at }) => {
                    self.seq = seq + 1;
                    (Some(seq), Some(created_at), None)
                }
                Err(err) => {
                    tracing::warn!(
                        "session {}: failed to persist {kind} event at seq {seq}: {err}",
                        self.session_id
                    );
                    if announce_close {
                        self.announce_revision(self.current_author(), closed_turn);
                    }
                    self.announce_working_if_flipped(was_working);
                    return;
                }
            }
        };

        if let (Some(seq), Some(kind)) = (persisted_seq, turn_kind) {
            self.riders.push(RevisedTurn { seq, kind });
        }
        match committed_rev {
            // An exit tells viewers the session ended; a send is never stale against it.
            Some(rev) if exited => {
                self.rev = rev;
                self.announce_revision(author.clone(), closed_turn);
            }
            Some(rev) => {
                self.record_commit(rev, &author);
                self.announce_revision(author.clone(), closed_turn);
            }
            None if announce_close => {
                self.announce_revision(self.current_author(), closed_turn);
            }
            None => {}
        }

        if let Some(state) = lifecycle_for(&event).or(resumed.then_some(SessionState::Running)) {
            let _ = self.events.send(RuntimeEvent::SessionLifecycle {
                session_id: self.session_id.clone(),
                workstream_id: self.workstream_id.clone(),
                state,
            });
        }
        self.announce_working_if_flipped(was_working);
        self.announce_ask(&event);

        self.track_in_flight(&event, &author);
        self.track_compaction(&event);
        let delivery = SessionDelivery {
            epoch: self.epoch,
            delivery_ordinal: ordinal,
            persisted_seq,
            created_at,
            rev: self.rev,
            author,
            event,
        };
        tracing::trace!(
            session_id = %self.session_id,
            ordinal = delivery.delivery_ordinal,
            persisted_seq = ?delivery.persisted_seq,
            "fanning out session delivery"
        );
        self.attachments.retain(|_, attachment| {
            // Released clients render their own prompt optimistically and never dedupe an echo.
            if (!suppress_live || attachment.echo_user_messages) && !kept_streams {
                attachment.deliver(delivery.clone());
            }
            !attachment.detached()
        });
    }

    /// Who a delivery is attributed to; a UserMessage also settles its reservation and joins a turn.
    fn author_for(&mut self, event: &SessionEvent) -> Option<ClientRef> {
        let SessionEvent::UserMessage {
            client_message_id, ..
        } = event
        else {
            if !self.runs_turn() {
                match event {
                    SessionEvent::Init { .. } => self.unopened = Some(Unopened::default()),
                    event if opens_turn(event) => self.open_unprompted_turn(),
                    _ => {}
                }
            }
            return self.current_author();
        };
        // Follow-ups are reserved like sends; an unmatched message is author-less, nonce or not.
        self.echoed.extend(client_message_id.clone());
        while self.echoed.len() > ECHOES_KEPT {
            self.echoed.pop_front();
        }
        let author = client_message_id
            .as_ref()
            .and_then(|id| {
                let reserved = self.reservations.remove(id).map(|r| r.author);
                reserved.or_else(|| self.take_lapsed(id))
            })
            .flatten();
        if self.runs_turn() {
            // The running turn keeps its author; the harness may answer this after it or with it.
            self.next_turn = Some(author.clone());
        } else {
            self.open_turn(author.clone());
            self.next_turn = None;
        }
        author
    }

    /// Recording runs in its own task: it reads config and disk, which the actor never waits on.
    fn track_writes(&mut self, event: &SessionEvent) {
        let Some(attribution) = &self.attribution else {
            return;
        };
        match event {
            SessionEvent::ToolUse {
                id, name, input, ..
            } => {
                let paths = attribution::write_paths(name, input);
                if !paths.is_empty() {
                    self.pending_writes.insert(id.clone(), paths);
                }
            }
            SessionEvent::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => {
                if let Some(paths) = self.pending_writes.remove(tool_use_id)
                    && !is_error
                {
                    tokio::spawn(attribution.clone().record(self.session_id.clone(), paths));
                }
            }
            SessionEvent::Exited { .. } => self.pending_writes.clear(),
            _ => {}
        }
    }

    fn open_turn(&mut self, author: Option<ClientRef>) {
        self.in_turn = true;
        self.turn_since = Some(crate::store::now_ms());
        self.turn_author = author;
        self.unopened = None;
        let on_cut = self.cut_short.take().and_then(|held| held.on_cut);
        if let Some((turn, on_cut)) = self.turn_started_at().zip(on_cut) {
            on_cut(turn);
        }
    }

    fn runs_turn(&self) -> bool {
        self.in_turn && self.cut_short.is_none()
    }

    // WHY: claude starts a turn itself when its background task lands, with no message to open it.
    fn open_unprompted_turn(&mut self) {
        let on_cut = self.unopened.take().and_then(|unopened| unopened.on_cut);
        let parked = self.next_turn.take().flatten();
        self.open_turn(parked);
        if let Some((turn, on_cut)) = self.turn_started_at().zip(on_cut) {
            on_cut(turn);
        }
    }

    fn note_cut(&mut self, by: CutBy) {
        if self.in_turn || self.unopened.is_some() {
            self.cut_by = Some(by);
            self.last_cut = Some(by);
        }
    }

    async fn cut(
        &mut self,
        driver: &dyn AgentDriver,
        how: Halt,
        on_cut: Option<OnCut>,
    ) -> Result<Option<f64>> {
        let turn = self.turn_started_at();
        if let Some(on_cut) = on_cut {
            match (&mut self.cut_short, turn, &mut self.unopened) {
                (Some(held), ..) => held.on_cut = Some(on_cut),
                (None, Some(turn), _) => on_cut(turn),
                (None, None, Some(unopened)) => unopened.on_cut = Some(on_cut),
                (None, None, None) => {}
            }
        }
        self.record_stop(driver, matches!(how, Halt::Kill)).await;
        match how {
            Halt::Kill => {
                driver.kill();
                Ok(turn)
            }
            Halt::Interrupt(by) => {
                self.note_cut(by);
                driver.interrupt().map(|()| turn)
            }
        }
    }

    // WHY: written before the harness hears of the stop, so a crash can't bring back what it cut.
    async fn record_stop(&self, driver: &dyn AgentDriver, killed: bool) {
        let (open, cut) = (driver.open_prompts(), driver.unread_on_show());
        if open.is_empty() && cut.is_empty() && !killed {
            return;
        }
        let (db, sid, seq) = (self.db.clone(), self.session_id.clone(), self.seq);
        let stops: Vec<SessionStop> = open
            .into_iter()
            .map(|prompt| SessionStop {
                seq,
                client_message_id: prompt.client_message_id,
            })
            .collect();
        if let Err(e) = blocking(move || db.record_session_stops(&sid, &stops, &cut, killed)).await
        {
            tracing::warn!(
                "session {}: its Stop was not recorded: {e}",
                self.session_id
            );
        }
    }

    fn turn_started_at(&self) -> Option<f64> {
        self.turn_since.filter(|_| self.in_turn)
    }

    fn current_author(&self) -> Option<ClientRef> {
        self.turn_author.clone().filter(|_| self.in_turn)
    }

    /// Always closes: a parked mid-turn author waits for its turn's first item.
    fn close_turn(&mut self, exited: bool) {
        let on_cut = self.cut_short.take().and_then(|held| held.on_cut);
        if let Some((turn, on_cut)) = self.turn_started_at().zip(on_cut) {
            on_cut(turn);
        }
        self.in_turn = false;
        self.turn_since = None;
        self.turn_author = None;
        self.unopened = None;
        self.cut_by = None;
        if exited {
            self.next_turn = None;
            self.reservations.clear();
            self.lapsed.clear();
        }
    }

    fn settles_last_ask(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::PermissionAsk { request_id, .. }
            | SessionEvent::QuestionAsk { request_id, .. } => {
                self.open_asks.insert(request_id.clone());
                false
            }
            SessionEvent::PermissionResolved { request_id, .. }
            | SessionEvent::QuestionAnswered { request_id, .. } => {
                self.open_asks.remove(request_id) && self.open_asks.is_empty()
            }
            SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. } => {
                self.open_asks.clear();
                false
            }
            _ => false,
        }
    }

    fn record_commit(&mut self, rev: u64, author: &Option<ClientRef>) {
        self.rev = rev;
        match client_id(author) {
            Some(id) => {
                self.rev_by_author.insert(id.to_string(), rev);
            }
            // An unattributed turn is foreign to everyone.
            None => self.foreign_floor = rev,
        }
    }

    /// For clients not watching the session, whose dots and lists read `working` from the registry.
    fn announce_working(&self) {
        let _ = self.events.send(RuntimeEvent::SessionWorking {
            session_id: self.session_id.clone(),
            workstream_id: self.workstream_id.clone(),
            working: self.in_turn,
        });
    }

    fn announce_working_if_flipped(&self, was_working: bool) {
        if self.in_turn != was_working {
            self.announce_working();
        }
    }

    fn announce_revision(&mut self, author: Option<ClientRef>, closed_turn: Option<f64>) {
        let _ = self.events.send(RuntimeEvent::SessionRevised {
            session_id: self.session_id.clone(),
            workstream_id: self.workstream_id.clone(),
            rev: self.rev,
            turns: std::mem::take(&mut self.riders),
            author,
            working: self.in_turn,
            at: crate::store::now_ms(),
            closed_turn,
        });
    }

    fn track_in_flight(&mut self, event: &SessionEvent, author: &Option<ClientRef>) {
        match event {
            SessionEvent::PartialText {
                text,
                parent_id: None,
            } => {
                self.in_flight.text.push_str(text);
                self.in_flight.author = author.clone();
                (self.in_flight.save_due)
                    .get_or_insert_with(|| tokio::time::Instant::now() + REPLY_SAVED_EVERY);
            }
            SessionEvent::AssistantText {
                parent_id: None, ..
            }
            | SessionEvent::TurnDone { .. }
            | SessionEvent::Exited { .. } => self.in_flight = InFlightText::default(),
            _ => {}
        }
    }

    async fn save_reply_piece(&mut self) {
        self.in_flight.save_due = None;
        let start = self.in_flight.saved;
        let end = self.in_flight.text.len();
        if start == end {
            return;
        }
        let piece = self.in_flight.text[start..].to_string();
        let (db, sid) = (self.db.clone(), self.session_id.clone());
        match blocking(move || db.save_reply_piece(&sid, start, &piece)).await {
            Ok(()) => self.in_flight.saved = end,
            Err(e) => tracing::warn!(
                "session {}: its unfinished reply was not saved: {e}",
                self.session_id
            ),
        }
    }

    fn track_compaction(&mut self, event: &SessionEvent) {
        self.compacting = match event {
            SessionEvent::Compacting { active } => *active,
            SessionEvent::CompactBoundary { .. }
            | SessionEvent::TurnDone { .. }
            | SessionEvent::ProtocolError { .. }
            | SessionEvent::Relaunched { .. }
            | SessionEvent::Exited { .. } => false,
            _ => self.compacting,
        };
    }

    /// A compaction is never stored either, so a reader attaching during one is told.
    fn seed_compacting(&self, attachment: &mut LiveAttachment) {
        if !self.compacting {
            return;
        }
        attachment.deliver(SessionDelivery {
            epoch: self.epoch,
            delivery_ordinal: self.ordinal,
            persisted_seq: None,
            created_at: None,
            rev: self.rev,
            author: self.current_author(),
            event: SessionEvent::Compacting { active: true },
        });
    }

    // WHY: the log has no partial text, so a reader attaching mid-block would otherwise start mid-sentence.
    fn seed_in_flight(&self, attachment: &mut LiveAttachment) {
        self.seed_compacting(attachment);
        if self.in_flight.text.is_empty() {
            return;
        }
        attachment.deliver(SessionDelivery {
            epoch: self.epoch,
            delivery_ordinal: self.ordinal,
            persisted_seq: None,
            created_at: None,
            rev: self.rev,
            author: self.in_flight.author.clone(),
            event: SessionEvent::PartialText {
                text: self.in_flight.text.clone(),
                parent_id: None,
            },
        });
    }

    /// A rewind or restore: every reader reloads, so no earlier commit is anyone's own.
    fn reset(&mut self, rev: u64) {
        self.in_flight = InFlightText::default();
        self.compacting = false;
        self.rev = rev;
        self.reset_rev = rev;
        self.foreign_floor = rev;
        self.rev_by_author.clear();
        self.riders.clear();
        let was_working = std::mem::replace(&mut self.in_turn, false);
        self.turn_since = None;
        self.turn_author = None;
        self.next_turn = None;
        self.unopened = None;
        self.cut_short = None;
        let _ = self.events.send(RuntimeEvent::SessionReset {
            session_id: self.session_id.clone(),
            workstream_id: self.workstream_id.clone(),
            rev,
        });
        if was_working {
            self.announce_working();
        }
    }
}

// WHY: claude's `init` precedes the row that opens such a turn by seconds; a cut in between waits here.
#[derive(Default)]
struct Unopened {
    on_cut: Option<OnCut>,
}

// WHY: a turn cut by a send now stays open until the message it was cut for opens the next, so
// nobody reads the cut as the end of the work.
struct CutShort {
    at: tokio::time::Instant,
    on_cut: Option<OnCut>,
}

/// A send accepted but not yet committed; other authors' sends are checked against it.
struct Reservation {
    author: Option<ClientRef>,
    at: tokio::time::Instant,
    /// Resends a user row the log already holds, which its echo must not store again.
    replay: bool,
}

// A UserMessage the relay dropped on lag never releases its slot.
pub(crate) const RESERVATION_TTL: Duration = Duration::from_secs(30);
const ECHOES_KEPT: usize = 32;

const TURNS_PAGE_MAX: u32 = 2000;
// About a second of a 256 KiB/s link, so a call queued behind a page waits no longer.
const TURNS_PAGE_MAX_BYTES: usize = 256 * 1024;

fn client_id(author: &Option<ClientRef>) -> Option<&str> {
    author.as_ref().map(|a| a.client_id.as_str())
}

impl ActorState {
    /// Other authors' sends in flight as `me` sees them; no identity counts them all.
    fn foreign_in_flight(&self, me: Option<&str>) -> u64 {
        self.reservations
            .values()
            .filter(|r| me.is_none() || client_id(&r.author) != me)
            .count() as u64
    }

    /// What `me` would have to pull: an identified caller applies agents' turns live like its own.
    fn pullable_in_flight(&self, me: Option<&str>) -> u64 {
        self.reservations
            .values()
            .filter(|r| match me {
                None => true,
                Some(me) => {
                    client_id(&r.author) != Some(me)
                        && !r.author.as_ref().is_some_and(ClientRef::is_agent)
                }
            })
            .count() as u64
    }

    /// The rev `me` must have applied for its send to answer the latest state.
    fn foreign_rev(&self, me: Option<&str>) -> u64 {
        let in_flight = self.foreign_in_flight(me);
        if in_flight > 0 {
            // Their turns land after everything committed so far, `me`'s included.
            return self.rev + in_flight;
        }
        self.committed_foreign_rev(me)
    }

    fn committed_foreign_rev(&self, me: Option<&str>) -> u64 {
        self.rev_by_author
            .iter()
            .filter(|(id, _)| me != Some(id.as_str()))
            .map(|(_, rev)| *rev)
            .fold(self.foreign_floor, u64::max)
    }

    fn reserve(
        &mut self,
        id: String,
        answers: Option<Answers>,
        author: Option<ClientRef>,
        replay: bool,
    ) -> Result<()> {
        let me = client_id(&author);
        // WHY: a send now cuts ahead of the messages that still wait, so only what was read counts.
        let missed = answers.and_then(|seen| {
            let foreign = match seen.now {
                true => self.committed_foreign_rev(me),
                false => self.foreign_rev(me),
            };
            (seen.rev < foreign).then_some((seen.rev, foreign))
        });
        if let Some((seen, foreign)) = missed {
            return Err(CoreError::StaleTranscript {
                session_id: self.session_id.clone(),
                rev: foreign,
                committed_rev: self.rev,
                missing_turns: foreign - seen,
            });
        }
        self.reservations.insert(
            id,
            Reservation {
                author,
                at: tokio::time::Instant::now(),
                replay,
            },
        );
        Ok(())
    }

    fn next_expiry(&self) -> tokio::time::Instant {
        let held = self.cut_short.iter().map(|cut| cut.at);
        let oldest = self.reservations.values().map(|r| r.at).chain(held).min();
        oldest.map_or_else(tokio::time::Instant::now, |at| at + RESERVATION_TTL)
    }

    fn expire_reservations(&mut self) {
        let before = self.reservations.len();
        let expired = self
            .reservations
            .extract_if(|_, r| r.at.elapsed() >= RESERVATION_TTL)
            .map(|(id, reserved)| (id, reserved.author));
        self.lapsed.extend(expired);
        if self.reservations.len() < before {
            // Same rev, no turns: readers drop the in-flight count it carried.
            self.announce_revision(self.current_author(), None);
        }
    }

    fn expire_cut_short(&mut self) {
        let expired = self
            .cut_short
            .as_ref()
            .is_some_and(|cut| cut.at.elapsed() >= RESERVATION_TTL);
        if expired {
            let turn = self.turn_started_at();
            self.close_turn(false);
            self.announce_revision(None, turn);
            self.announce_working();
            self.publish_glance();
        }
    }

    fn take_lapsed(&mut self, id: &str) -> Option<Option<ClientRef>> {
        let at = self.lapsed.iter().position(|(lapsed, _)| lapsed == id)?;
        self.lapsed.remove(at).map(|(_, author)| author)
    }

    fn took_in(&self, id: &str) -> bool {
        self.reservations.contains_key(id)
            || self.lapsed.iter().any(|(lapsed, _)| lapsed == id)
            || self.echoed.iter().any(|echoed| echoed == id)
    }

    fn release_reservation(&mut self, id: &str) {
        self.lapsed.retain(|(lapsed, _)| lapsed != id);
        if self.reservations.remove(id).is_some() {
            self.announce_revision(self.current_author(), None);
        }
    }
}

impl ActorState {
    fn announce_ask(&self, event: &SessionEvent) {
        let (request, need, body, tool) = match event {
            SessionEvent::PermissionAsk {
                request_id,
                tool_name,
                input,
                ..
            } => (
                request_id.clone(),
                "needs permission",
                glance::activity(tool_name, crate::tool_actions::parse_input(input).as_ref()),
                Some(tool_name.clone()),
            ),
            SessionEvent::QuestionAsk {
                request_id,
                questions,
                ..
            } => (
                request_id.clone(),
                "has a question",
                (questions.first().map(|q| q.question.clone())).unwrap_or_default(),
                None,
            ),
            _ => return,
        };
        let author = self.current_author().filter(|author| !author.is_agent());
        let (db, events) = (self.db.clone(), self.events.clone());
        let (session_id, workstream_id) = (self.session_id.clone(), self.workstream_id.clone());
        // Off the actor: a row read must not hold up the event stream.
        tokio::spawn(async move {
            let id = session_id.clone();
            let row = match blocking(move || db.get_session(&id)).await {
                Ok(Some(row)) => row,
                Ok(None) => return,
                Err(e) => {
                    tracing::warn!("session {session_id}: its ask was not announced: {e}");
                    return;
                }
            };
            let name = agent_label(&row);
            let own_goal = (row.goal.as_ref()).is_some_and(|g| g.status == GoalStatus::Running);
            let driver = author.filter(|_| !own_goal).map(|a| a.client_id);
            let _ = events.send(RuntimeEvent::UiRequested {
                request: UiRequest::Notify {
                    workstream_id,
                    title: format!("{name} {need}"),
                    body,
                    session_id: Some(session_id),
                    terminal_id: None,
                    from_lead: false,
                    about: None,
                    asking: Some(Asking {
                        driver,
                        tool,
                        request: Some(request),
                    }),
                },
            });
        });
    }
}

pub(super) fn messages_of(stored: &StoredEvent) -> Vec<String> {
    match decode_raw_event(&stored.payload) {
        Ok(SessionEvent::UserMessage {
            client_message_id, ..
        }) => client_message_id.into_iter().collect(),
        Ok(SessionEvent::Rewound { removed, .. }) => removed,
        _ => Vec::new(),
    }
}

fn declined_in(stored: &StoredEvent) -> Vec<String> {
    match decode_raw_event(&stored.payload) {
        Ok(SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            ..
        }) if ["cancelled", WITHDRAWN].contains(&state.as_str()) => vec![command_uuid],
        Ok(SessionEvent::Rewound { declined, .. }) => declined,
        _ => Vec::new(),
    }
}

fn taken_back_in(stored: &StoredEvent) -> Vec<String> {
    match decode_raw_event(&stored.payload) {
        Ok(SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            ..
        }) if state == WITHDRAWN => vec![command_uuid],
        Ok(SessionEvent::Rewound { taken_back, .. }) => taken_back,
        _ => Vec::new(),
    }
}

// WHY: a rewind whose launch never came leaves the harness with the turns it held before that one.
fn owed_in(cut: &[StoredEvent]) -> Vec<PriorTurns> {
    let last = (cut.iter().rev()).find(|row| ["init", "rewound"].contains(&row.kind.as_str()));
    match last.map(|row| decode_raw_event(&row.payload)) {
        Some(Ok(SessionEvent::Rewound { owed, .. })) => owed,
        _ => Vec::new(),
    }
}

fn cut_log(
    db: &Db,
    session_id: &str,
    cutoff: i64,
    waiting: &[String],
    live_rewound: bool,
    state: SessionState,
) -> Result<Rewind> {
    let mutation = SessionRowMutation {
        state: FieldOp::Set(state),
        ..Default::default()
    };
    let held = db.prior_turns(session_id)?;
    let boundary = |removed: &[StoredEvent]| {
        let owed = match live_rewound {
            true => Vec::new(),
            false => owed_in(removed).into_iter().chain([held]).collect(),
        };
        boundary_of(removed, waiting, owed)
    };
    db.rewind_session_events(session_id, cutoff, waiting, boundary, mutation)
}

pub(crate) fn finish_rewinds(db: &Db) -> Result<usize> {
    let asked = db.asked_rewinds()?;
    for AskedRewind {
        session_id,
        cutoff,
        waiting,
    } in &asked
    {
        cut_log(db, session_id, *cutoff, waiting, false, SessionState::Idle)?;
        db.delete_pending_wake(session_id)?;
    }
    Ok(asked.len())
}

fn boundary_of(cut: &[StoredEvent], waiting: &[String], owed: Vec<PriorTurns>) -> SessionEvent {
    let removed: Vec<String> = cut.iter().flat_map(messages_of).collect();
    let unread = || waiting.iter().filter(|id| !removed.contains(id)).cloned();
    SessionEvent::Rewound {
        declined: cut.iter().flat_map(declined_in).chain(unread()).collect(),
        taken_back: cut.iter().flat_map(taken_back_in).chain(unread()).collect(),
        removed,
        owed,
    }
}

// WHY: subagent rows and late tool results can follow a turn's end; nothing would close a turn they opened.
fn opens_turn(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Thinking {
            parent_id: None,
            ..
        } | SessionEvent::ToolUse {
            parent_id: None,
            ..
        } | SessionEvent::AssistantText {
            parent_id: None,
            injected: false,
            ..
        }
    )
}

fn speaks(event: &SessionEvent) -> bool {
    opens_turn(event) || matches!(event, SessionEvent::PartialText { .. })
}

fn ends_or_starts(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Init { .. }
            | SessionEvent::UserMessage { .. }
            | SessionEvent::TurnDone { .. }
            | SessionEvent::Exited { .. }
    )
}

fn lifecycle_for(event: &SessionEvent) -> Option<SessionState> {
    match event {
        SessionEvent::Init { .. } => Some(SessionState::Running),
        SessionEvent::PermissionAsk { .. } => Some(SessionState::AwaitingPermission),
        SessionEvent::QuestionAsk { .. } => Some(SessionState::AwaitingQuestion),
        SessionEvent::Exited { outcome, .. } if outcome.is_reportable() => Some(outcome.state()),
        _ => None,
    }
}

/// The session timeline a support log needs; payloads stay out of it.
fn log_lifecycle(session_id: &str, event: &SessionEvent) {
    match event {
        SessionEvent::Exited {
            outcome,
            code,
            stderr_tail,
        } => {
            let stderr =
                crate::redact::url_credentials(crate::redact::tail(stderr_tail.trim(), 500));
            match outcome {
                ExitOutcome::Crashed | ExitOutcome::SpawnFailed => tracing::warn!(
                    "session {session_id} exited: {outcome:?}, code {code:?}: {stderr}"
                ),
                _ => tracing::info!("session {session_id} exited: {outcome:?}, code {code:?}"),
            }
        }
        SessionEvent::Relaunched { .. } => {
            tracing::info!("session {session_id}: harness relaunched")
        }
        SessionEvent::ProtocolError { detail, .. } => {
            tracing::debug!("session {session_id}: unrecognised harness output: {detail}")
        }
        _ => {}
    }
}

fn row_mutation_for(event: &SessionEvent) -> SessionRowMutation {
    match event {
        SessionEvent::Init {
            provider_session_id,
            model,
            ..
        } => SessionRowMutation {
            provider_session_id: FieldOp::Set(provider_session_id.clone()),
            model: model.clone().map(FieldOp::Set).unwrap_or(FieldOp::Clear),
            state: FieldOp::Set(SessionState::Running),
            // A resumed harness is live again, so an earlier end and its reason no longer hold.
            ended_at: FieldOp::Clear,
            exit_summary: FieldOp::Clear,
            ..Default::default()
        },
        SessionEvent::PermissionAsk { .. } => SessionRowMutation {
            state: FieldOp::Set(SessionState::AwaitingPermission),
            ..Default::default()
        },
        SessionEvent::QuestionAsk { .. } => SessionRowMutation {
            state: FieldOp::Set(SessionState::AwaitingQuestion),
            ..Default::default()
        },
        SessionEvent::CommandLifecycle {
            command_uuid,
            state,
            ..
        } if state == WITHDRAWN => SessionRowMutation {
            reads: Some(HeldRelease::Any(command_uuid.clone())),
            ..Default::default()
        },
        SessionEvent::AssistantText {
            parent_id: None, ..
        } => SessionRowMutation {
            ends_reply: true,
            ..Default::default()
        },
        SessionEvent::TurnDone { cost_usd, .. } => SessionRowMutation {
            cost_usd: cost_usd.map(FieldOp::Set).unwrap_or(FieldOp::Unchanged),
            state: FieldOp::Set(SessionState::Running),
            ends_reply: true,
            ..Default::default()
        },
        SessionEvent::Exited { outcome, .. } if !outcome.is_reportable() => SessionRowMutation {
            clear_orphans: true,
            ..Default::default()
        },
        SessionEvent::Exited {
            outcome,
            stderr_tail,
            ..
        } => {
            let summary = (!stderr_tail.is_empty()).then(|| stderr_tail.clone());
            SessionRowMutation {
                state: FieldOp::Set(outcome.state()),
                ended_at: FieldOp::Set(crate::store::now_ms()),
                exit_summary: summary.map(FieldOp::Set).unwrap_or(FieldOp::Clear),
                clear_orphans: true,
                ..Default::default()
            }
        }
        _ => SessionRowMutation::default(),
    }
}
