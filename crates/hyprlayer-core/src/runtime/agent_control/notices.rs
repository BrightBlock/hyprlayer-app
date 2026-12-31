//! A spawned child's asks and turn-end reports, pushed into its spawner's conversation. A notice
//! is no agent hop, and a grandchild reaches the Lead only through its own parent.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hyprlayer_models::session::{Question, QuestionAnswers, Session};
use hyprlayer_models::{
    AgentCaller, AgentSignal, CutBy, GoalStatus, PendingPrompt, PtyAgentState, RuntimeEvent,
    SessionState,
};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::oneshot::{self, error::TryRecvError};
use tokio::sync::watch;

use super::AgentControlService;
use super::prompts::shown_prompt;
use super::pty_agents::{PtySnapshot, asking};
use super::spawn::session_label;
use super::wake::author;
use crate::agent::{AgentDriver, AskReply, AskTaken};
use crate::claude::SessionEvent;
use crate::error::{CoreError, Result};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::sessions::OnCut;
use crate::runtime::sessions::wake::open_background_tasks;
use crate::runtime::shutdown::TrackedTask;
use crate::store::SessionLogEntry;

const HAND_ON_POLL: std::time::Duration = std::time::Duration::from_millis(10);
const REPLY_CHARS: usize = 8_000;

type Waits = HashMap<(String, String), Told>;

#[derive(Default)]
struct Told {
    live_waits: usize,
    newest: Option<ChildTurn>,
}

impl Told {
    fn reached(&self, turn: ChildTurn) -> Option<Unsent> {
        match self.newest.is_some_and(|told| told.covers(turn)) {
            _ if self.live_waits > 0 => Some(Unsent::SpawnerWaits),
            true => Some(Unsent::SpawnerKnows),
            false => None,
        }
    }

    fn tell(&mut self, turn: ChildTurn) {
        self.newest = Some(self.newest.map_or(turn, |was| was.newest(turn)));
    }

    fn is_empty(&self) -> bool {
        self.live_waits == 0 && self.newest.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Unsent {
    CutBySpawner,
    FollowupDue,
    FollowupSent,
    LaterTurnEnded,
    SpawnerWaits,
    SpawnerKnows,
    GoalRunning,
    TasksOpen(usize),
    AskEndTold,
    NothingRan,
}

impl fmt::Display for Unsent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unsent::CutBySpawner => f.write_str("its spawner cut it"),
            Unsent::FollowupDue => f.write_str("held until its follow-up is sent or given up"),
            Unsent::FollowupSent => f.write_str("its follow-up was sent"),
            Unsent::LaterTurnEnded => f.write_str("a later turn ended while it was held"),
            Unsent::SpawnerWaits => f.write_str("its spawner is waiting on it"),
            Unsent::SpawnerKnows => f.write_str("its spawner already has it"),
            Unsent::GoalRunning => f.write_str("its goal is still running"),
            Unsent::TasksOpen(open) => write!(f, "{open} background task(s) still open"),
            Unsent::AskEndTold => f.write_str("the end of its ask was already told"),
            Unsent::NothingRan => f.write_str("nothing ran in it"),
        }
    }
}

/// A child's turn, as a wait tells turns apart: a session's by when it opened (`closed_turn`),
/// a terminal's by its count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ChildTurn {
    Opened(f64),
    Count(u64),
}

impl ChildTurn {
    /// A wait that returned at `self` handed over `turn`: it opened before then.
    fn covers(self, turn: ChildTurn) -> bool {
        match (self, turn) {
            (ChildTurn::Opened(returned), ChildTurn::Opened(opened)) => opened <= returned,
            (ChildTurn::Count(handed), ChildTurn::Count(count)) => count <= handed,
            _ => false,
        }
    }

    fn newest(self, other: ChildTurn) -> ChildTurn {
        match self.covers(other) {
            true => self,
            false => other,
        }
    }
}

/// A child's ask whose notice its spawner was sent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RelayedAsk {
    Pty {
        terminal_id: String,
        ask: u64,
    },
    Session {
        session_id: String,
        request_id: String,
    },
}

impl RelayedAsk {
    pub(crate) fn child(&self) -> &str {
        match self {
            RelayedAsk::Pty { terminal_id, .. } => terminal_id,
            RelayedAsk::Session { session_id, .. } => session_id,
        }
    }
}

/// Who was told of a relayed ask.
#[derive(Debug, Clone)]
pub(crate) struct Relay {
    spawner: AgentCaller,
    project: String,
}

#[derive(Default)]
pub(crate) struct ChildNotices {
    awaited: Mutex<Waits>,
    relayed: Mutex<HashMap<RelayedAsk, Relay>>,
    /// Relayed asks answered in the child's own tab whose notice the spawner has yet to read.
    settled: Mutex<HashSet<RelayedAsk>>,
    /// Asks whose end without the spawner's answer a path took on telling it: each is told once,
    /// whether by a settle or by the end of the turn that closed it. `forget` keeps them: a told
    /// end told again would revive its spent notice.
    ends: Mutex<HashSet<RelayedAsk>>,
    halted: Mutex<HashMap<String, Vec<f64>>>,
    /// Children asking again while their spawner, named here, holds a relay question of an
    /// earlier ask open: the child's next event checks that question again.
    watched: Mutex<HashMap<String, String>>,
    /// Each child's newest notice, which closes once it is sent or dropped.
    lines: Mutex<HashMap<String, oneshot::Receiver<()>>>,
    continued: Mutex<HashMap<String, Continued>>,
    stopping: watch::Sender<bool>,
}

type HeldEnd = (f64, f64);
type TurnEnd = Result<HeldEnd, Unsent>;

// WHY: ship's `/describe_pr` and codex's phase two are a second turn the server sends, so the
// first turn's end is no report. Turns are told apart by order, never by their ms stamps.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Continued {
    sent: bool,
    first: FirstEnd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FirstEnd {
    Unseen,
    Seen(Option<HeldEnd>),
    Passed(Option<HeldEnd>),
}

/// A notice's place in its child's line: each one waits for the notice raised before it, as
/// every one waits on its own for its spawner to be free, and the first to see that goes first.
pub(crate) struct Place {
    ahead: Option<oneshot::Receiver<()>>,
    _gone: oneshot::Sender<()>,
}

impl Place {
    /// Returns once the child's earlier notice has been sent, dropped or kept for a relaunch.
    pub(crate) async fn reached(&mut self) {
        if let Some(ahead) = self.ahead.take() {
            let _ = ahead.await;
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held while a wait runs; a turn end it returns isn't noticed again.
pub(crate) struct Awaiting {
    notices: Arc<ChildNotices>,
    key: (String, String),
    handed: Option<ChildTurn>,
}

impl Awaiting {
    /// Only a wait that returned an idle child covers the end of `handed`, its last turn, and of
    /// the turns before it; a timeout covers none, and a turn opened after it is reported.
    pub(crate) fn returned(mut self, handed: Option<ChildTurn>) {
        self.handed = handed;
    }
}

impl Drop for Awaiting {
    fn drop(&mut self) {
        if let Some(told) = self.notices.lock().get_mut(&self.key) {
            told.live_waits = told.live_waits.saturating_sub(1);
            if let Some(handed) = self.handed {
                told.tell(handed);
            }
        }
    }
}

impl ChildNotices {
    fn lock(&self) -> MutexGuard<'_, Waits> {
        let mut waits = locked(&self.awaited);
        waits.retain(|_, told| !told.is_empty());
        waits
    }

    // WHY: a wait hands a turn over only after its close is broadcast, so with `awaited` locked
    // and nothing left to read, no queued close needs these records. Locks `awaited`, then
    // `lines`; nothing locks them the other way round.
    fn drop_exited(&self, exited: &mut HashSet<String>, all_read: impl FnOnce() -> bool) {
        let mut waits = self.lock();
        if !all_read() {
            return;
        }
        let waited: HashSet<String> = waits
            .iter()
            .filter(|(_, told)| told.live_waits > 0)
            .map(|((child, _), _)| child.clone())
            .collect();
        let lines = self.open_lines();
        let done: HashSet<String> = exited
            .extract_if(|child| !waited.contains(child) && !lines.contains_key(child))
            .collect();
        waits.retain(|(child, _), _| !done.contains(child));
    }

    fn children_told(&self) -> HashSet<String> {
        self.lock().keys().map(|(child, _)| child.clone()).collect()
    }

    fn open_lines(&self) -> MutexGuard<'_, HashMap<String, oneshot::Receiver<()>>> {
        let mut lines = locked(&self.lines);
        lines.retain(|_, newest| matches!(newest.try_recv(), Err(TryRecvError::Empty)));
        lines
    }

    /// The next place in `child`'s line. Take it where the notice is raised, before any await.
    pub(crate) fn line_up(&self, child: &str) -> Place {
        let (gone, last) = oneshot::channel();
        Place {
            ahead: self.open_lines().insert(child.to_string(), last),
            _gone: gone,
        }
    }

    pub(crate) async fn server_stopping(&self) {
        let _ = (self.stopping.subscribe())
            .wait_for(|stopping| *stopping)
            .await;
    }

    pub(crate) fn is_server_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    pub(crate) fn server_stops(&self) {
        self.stopping.send_replace(true);
    }

    pub(crate) async fn hand_on_all(&self) {
        while self.any_in_line() {
            tokio::time::sleep(HAND_ON_POLL).await;
        }
    }

    fn any_in_line(&self) -> bool {
        locked(&self.lines)
            .values_mut()
            .any(|newest| matches!(newest.try_recv(), Err(TryRecvError::Empty)))
    }

    pub(crate) fn relay(&self, ask: RelayedAsk, spawner: AgentCaller, project: String) {
        locked(&self.relayed).insert(ask, Relay { spawner, project });
    }

    /// The spawner is answering it itself, so no notice is owed.
    pub(crate) fn take_relay(&self, ask: &RelayedAsk) -> Option<Relay> {
        locked(&self.relayed).remove(ask)
    }

    /// Settles `ask`: takes its relay and marks the settle unread in one step, so whichever path
    /// tells the spawner first spends the one mark (`read_settle`, `read_settles`). `None` once
    /// another path took on telling its end.
    fn settle_relay(&self, ask: &RelayedAsk) -> Option<Relay> {
        let mut relayed = locked(&self.relayed);
        let relay = relayed.remove(ask)?;
        if !locked(&self.ends).insert(ask.clone()) {
            return None;
        }
        locked(&self.settled).insert(ask.clone());
        Some(relay)
    }

    /// The end of the turn that closed `asks` tells their end, unless a settle took on any of them.
    /// Its notice is a settle's: unread until sent, or until the spawner learns another way.
    fn claim_ends(&self, asks: &[RelayedAsk]) -> bool {
        let mut ends = locked(&self.ends);
        if asks.iter().any(|ask| ends.contains(ask)) {
            return false;
        }
        ends.extend(asks.iter().cloned());
        locked(&self.settled).extend(asks.iter().cloned());
        true
    }

    fn put_back(&self, ask: RelayedAsk, relay: Relay) {
        locked(&self.relayed).insert(ask, relay);
    }

    fn relays_of(&self, child: &str) -> Vec<RelayedAsk> {
        locked(&self.relayed)
            .keys()
            .filter(|ask| ask.child() == child)
            .cloned()
            .collect()
    }

    fn relayed_children(&self) -> HashSet<String> {
        locked(&self.relayed)
            .keys()
            .map(|ask| ask.child().to_string())
            .collect()
    }

    /// The spawner stopped the child, or learned its asks were answered: nothing about them is owed.
    pub(crate) fn forget(&self, child: &str) {
        locked(&self.relayed).retain(|ask, _| ask.child() != child);
        locked(&self.settled).retain(|ask| ask.child() != child);
    }

    fn halt(&self, child: &str, turn: f64) {
        locked(&self.halted)
            .entry(child.to_string())
            .or_default()
            .push(turn);
    }

    /// True, once, for the end of the turn the spawner cut off: it already knows the outcome. The
    /// end of a later turn means the cut turn's end was missed, so its mark goes unspent.
    fn take_halt(&self, child: &str, closed: f64) -> bool {
        let mut halted = locked(&self.halted);
        let Some(marks) = halted.get_mut(child) else {
            return false;
        };
        let cut = marks.contains(&closed);
        marks.retain(|turn| *turn > closed);
        if marks.is_empty() {
            halted.remove(child);
        }
        cut
    }

    fn watch(&self, child: &str, spawner: &str) {
        locked(&self.watched).insert(child.to_string(), spawner.to_string());
    }

    fn unwatch(&self, child: &str) -> Option<String> {
        locked(&self.watched).remove(child)
    }

    fn drop_sent_followup(&self, child: &str) {
        // WHY: the follow-up task settles an unsent follow-up itself, even after the child exits.
        locked(&self.continued).retain(|of, c| of != child || !c.sent);
    }

    pub(crate) fn owe_followup(&self, child: &str) {
        locked(&self.continued).insert(
            child.to_string(),
            Continued {
                sent: false,
                first: FirstEnd::Unseen,
            },
        );
    }

    pub(crate) fn owes_followup(&self, child: &str) -> bool {
        locked(&self.continued).contains_key(child)
    }

    fn hold_turn_end(&self, child: &str, end: TurnEnd) -> (TurnEnd, Option<HeldEnd>) {
        let mut continued = locked(&self.continued);
        let Some(c) = continued.get_mut(child) else {
            return (end, None);
        };
        match c.first {
            FirstEnd::Unseen => {
                c.first = FirstEnd::Seen(end.ok().filter(|_| !c.sent));
                let why = match c.sent {
                    true => Unsent::FollowupSent,
                    false => Unsent::FollowupDue,
                };
                (end.and(Err(why)), None)
            }
            _ if c.sent => {
                continued.remove(child);
                (end, None)
            }
            FirstEnd::Seen(held) | FirstEnd::Passed(held) => {
                c.first = FirstEnd::Passed(held.filter(|_| end.is_err()));
                (end, held.filter(|_| end.is_ok()))
            }
        }
    }

    // WHY: a sent follow-up's turn opens only when the harness echoes it, so the child reads as
    // working until a turn opens after the first close.
    fn followup_opened(&self, child: &str) {
        let mut continued = locked(&self.continued);
        if continued
            .get(child)
            .is_some_and(|c| c.sent && c.first != FirstEnd::Unseen)
        {
            continued.remove(child);
        }
    }

    // WHY: a lag may have lost the first close, so no later close is held in its place.
    fn closes_lost(&self) {
        locked(&self.continued)
            .values_mut()
            .filter(|c| c.first == FirstEnd::Unseen)
            .for_each(|c| c.first = FirstEnd::Seen(None));
    }

    fn settle_followup(&self, child: &str, sent: bool) -> Option<HeldEnd> {
        let mut continued = locked(&self.continued);
        let first = continued.get(child).filter(|c| !c.sent)?.first;
        let (owed, held) = match (first, sent) {
            (FirstEnd::Unseen, true) => (Some(FirstEnd::Unseen), None),
            (FirstEnd::Seen(held), true) => (Some(FirstEnd::Seen(None)), held),
            (FirstEnd::Unseen, false) => (None, None),
            (FirstEnd::Seen(held) | FirstEnd::Passed(held), _) => (None, held),
        };
        match owed {
            Some(first) => continued.insert(child.to_string(), Continued { sent, first }),
            None => continued.remove(child),
        };
        held
    }

    fn unread_settle(&self, ask: &RelayedAsk) -> bool {
        locked(&self.settled).contains(ask)
    }

    pub(crate) fn read_settle(&self, ask: &RelayedAsk) {
        locked(&self.settled).remove(ask);
    }

    /// The spawner learned `ask` ended from its own refused answer: its relay is spent, and the
    /// close of a turn that withdrew it has nothing left to tell.
    fn end_told(&self, ask: RelayedAsk) {
        let mut relayed = locked(&self.relayed);
        relayed.remove(&ask);
        locked(&self.ends).insert(ask);
    }

    /// The spawner tried to answer the child and was told it already was.
    fn read_settles(&self, child: &str) {
        locked(&self.settled).retain(|ask| ask.child() != child);
    }

    pub(crate) fn awaiting(self: &Arc<Self>, child: &str, waiter: &str) -> Awaiting {
        let key = (child.to_string(), waiter.to_string());
        self.lock().entry(key.clone()).or_default().live_waits += 1;
        Awaiting {
            notices: self.clone(),
            key,
            handed: None,
        }
    }

    pub(crate) fn awaited(&self, child: &str, hearer: &str, turn: ChildTurn) -> bool {
        self.heard(child, hearer, turn).is_some()
    }

    fn heard(&self, child: &str, hearer: &str, turn: ChildTurn) -> Option<Unsent> {
        self.lock()
            .get(&(child.to_string(), hearer.to_string()))
            .and_then(|told| told.reached(turn))
    }

    fn claim_turn(&self, child: &str, hearer: &str, turn: ChildTurn) -> bool {
        let mut waits = self.lock();
        let told = waits
            .entry((child.to_string(), hearer.to_string()))
            .or_default();
        if told.reached(turn).is_some() {
            return false;
        }
        told.tell(turn);
        true
    }

    fn tell_turn(&self, child: &str, hearer: &str, turn: ChildTurn) {
        self.lock()
            .entry((child.to_string(), hearer.to_string()))
            .or_default()
            .tell(turn);
    }
}

/// What a queued child notice depends on still being true when its parent is ready to read it;
/// notices whose prompt or state has already moved on are dropped at delivery time.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NoticeGuard {
    /// Any PTY prompt or ask notice; stays valid as long as the child is still asking, even if
    /// `prompt_id` changes from a PTY resize or a chained prompt while remaining in asking.
    /// `ask` is the snapshot's ask it was raised for: once that one is answered, a later ask
    /// sends its own notice. A notice read back from its text has none.
    PtyAsking {
        terminal_id: String,
        ask: Option<u64>,
    },
    PtyIdle {
        terminal_id: String,
        spawner_id: String,
        turn: u64,
    },
    SessionPrompt {
        session_id: String,
        request_id: String,
    },
    SessionIdle {
        session_id: String,
        spawner_id: String,
        /// When the turn it reports opened.
        turn: f64,
    },
    /// The child's relayed ask was answered in its own tab, and the spawner hasn't learned so.
    AskSettled { ask: RelayedAsk },
}

impl NoticeGuard {
    pub(crate) async fn still_valid(&self, rt: &HyprlayerRuntime) -> bool {
        match self {
            NoticeGuard::PtyAsking { terminal_id, ask } => rt
                .pty_agents
                .snapshot(terminal_id)
                .is_some_and(|now| asking(now.agent.state) && ask.is_none_or(|ask| ask == now.ask)),
            NoticeGuard::PtyIdle {
                terminal_id,
                spawner_id,
                turn,
            } => {
                if rt
                    .child_notices
                    .awaited(terminal_id, spawner_id, ChildTurn::Count(*turn))
                {
                    return false;
                }
                match rt.pty_agents.snapshot(terminal_id) {
                    Some(now) => match now.agent.state {
                        PtyAgentState::Idle => !now.prompt_owed && now.turn == *turn,
                        // Between SessionEnd and PTY release, the child is already Exited.
                        PtyAgentState::Exited => now.turn == *turn,
                        _ => false,
                    },
                    // The child exited after finishing its turn: keep delivering its final report.
                    None => true,
                }
            }
            NoticeGuard::SessionPrompt {
                session_id,
                request_id: wanted,
            } => match rt.agent_control().open_session_prompts(session_id).await {
                Ok(prompts) => prompts.iter().any(|p| request_id(p) == wanted),
                Err(_) => true,
            },
            NoticeGuard::SessionIdle {
                session_id,
                spawner_id,
                turn,
            } => !rt
                .child_notices
                .awaited(session_id, spawner_id, ChildTurn::Opened(*turn)),
            NoticeGuard::AskSettled { ask } => rt.child_notices.unread_settle(ask),
        }
    }

    fn turn_end(&self) -> Option<(&str, &str, ChildTurn)> {
        match self {
            NoticeGuard::PtyIdle {
                terminal_id,
                spawner_id,
                turn,
            } => Some((terminal_id, spawner_id, ChildTurn::Count(*turn))),
            NoticeGuard::SessionIdle {
                session_id,
                spawner_id,
                turn,
            } => Some((session_id, spawner_id, ChildTurn::Opened(*turn))),
            _ => None,
        }
    }

    pub(crate) fn claim(&self, rt: &HyprlayerRuntime) -> bool {
        self.turn_end()
            .is_none_or(|(child, hearer, turn)| rt.child_notices.claim_turn(child, hearer, turn))
    }

    pub(crate) fn told(&self, rt: &HyprlayerRuntime) {
        if let Some((child, hearer, turn)) = self.turn_end() {
            rt.child_notices.tell_turn(child, hearer, turn);
        }
    }

    pub(crate) fn heard_by(self, hearer: &str) -> NoticeGuard {
        match self {
            NoticeGuard::PtyIdle {
                terminal_id, turn, ..
            } => NoticeGuard::PtyIdle {
                terminal_id,
                spawner_id: hearer.to_string(),
                turn,
            },
            NoticeGuard::SessionIdle {
                session_id, turn, ..
            } => NoticeGuard::SessionIdle {
                session_id,
                spawner_id: hearer.to_string(),
                turn,
            },
            guard => guard,
        }
    }

    pub(crate) fn log_dropped(&self, hearer: &str, why: impl fmt::Display) {
        match self {
            NoticeGuard::SessionIdle {
                session_id, turn, ..
            } => tracing::info!(
                "session {session_id}: turn {turn} ended, its notice to {hearer} was dropped: {why}"
            ),
            NoticeGuard::AskSettled {
                ask:
                    RelayedAsk::Session {
                        session_id,
                        request_id,
                    },
            } => tracing::info!(
                "session {session_id}: ask {request_id} ended, its notice to {hearer} was dropped: {why}"
            ),
            guard => tracing::debug!("dropping a notice to {hearer}: {why}: {guard:?}"),
        }
    }

    /// The ask an ask notice relays: one read back from its text is the terminal's current ask.
    pub(crate) fn relayed_ask(&self, rt: &HyprlayerRuntime) -> Option<RelayedAsk> {
        match self {
            NoticeGuard::PtyAsking { terminal_id, ask } => Some(RelayedAsk::Pty {
                terminal_id: terminal_id.clone(),
                ask: ask.or_else(|| rt.pty_agents.snapshot(terminal_id).map(|now| now.ask))?,
            }),
            NoticeGuard::SessionPrompt {
                session_id,
                request_id,
            } => Some(RelayedAsk::Session {
                session_id: session_id.clone(),
                request_id: request_id.clone(),
            }),
            _ => None,
        }
    }
}

/// Parses a held notice's text back into its prompt/ask guard so stale notices persisted in
/// `held_messages` are dropped when a Lead relaunches or flushes them later.
pub(crate) fn guard_from_notice_text(text: &str) -> Option<NoticeGuard> {
    let rest = text.strip_prefix("[from hyprlayer]\n\nYour agent \"")?;
    let (_, after_label) = rest.split_once("\" (")?;
    let (target, body) = after_label.split_once(") ")?;
    let (kind, id) = target.split_once(' ')?;
    if id.is_empty() {
        return None;
    }
    match kind {
        "terminal" if body.starts_with("is asking:\n\n") => {
            let tail = body.rsplit_once("Answer with answer_prompt (prompt_id ")?.1;
            let prompt_id = tail.strip_suffix("), or relay it to the user.")?;
            (!prompt_id.is_empty()).then(|| NoticeGuard::PtyAsking {
                terminal_id: id.to_string(),
                ask: None,
            })
        }
        "terminal"
            if body.starts_with("is waiting on a permission prompt")
                || body.starts_with("is waiting on a prompt.") =>
        {
            Some(NoticeGuard::PtyAsking {
                terminal_id: id.to_string(),
                ask: None,
            })
        }
        "session"
            if body.starts_with("asks permission to run ")
                || body.starts_with("asks a question:\n") =>
        {
            let tail = body.rsplit_once("(request_id ")?.1;
            let req_id = tail.strip_suffix("), or relay it to the user.")?;
            (!req_id.is_empty()).then(|| NoticeGuard::SessionPrompt {
                session_id: id.to_string(),
                request_id: req_id.to_string(),
            })
        }
        _ => None,
    }
}

/// True when `text` is a prompt/ask notice whose underlying prompt is no longer open.
pub(crate) async fn is_stale_notice(rt: &HyprlayerRuntime, text: &str) -> bool {
    match guard_from_notice_text(text) {
        Some(guard) => !guard.still_valid(rt).await,
        None => false,
    }
}

// WHY: the worker reads events late, so one may be about an earlier turn or process than the
// child's current one: it never proves what is true of the child now.
#[derive(Default)]
struct Children {
    noticed: HashMap<String, HashSet<String>>,
    exited: HashSet<String>,
}

pub(crate) fn spawn_worker(
    notices: Arc<ChildNotices>,
    runtime: &Arc<HyprlayerRuntime>,
) -> TrackedTask {
    let mut events = runtime.events.subscribe();
    let runtime = Arc::downgrade(runtime);
    TrackedTask::spawn(async move |stop| {
        let mut children = Children::default();
        let mut stopping = false;
        loop {
            let event = match stopping {
                true => match events.try_recv() {
                    Ok(event) => Ok(event),
                    Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                        Err(RecvError::Lagged(missed))
                    }
                    Err(_) => return,
                },
                false => tokio::select! {
                    event = events.recv() => event,
                    _ = stop.notified() => {
                        stopping = true;
                        continue;
                    }
                },
            };
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            match event {
                Ok(event) => {
                    if let Some(child) = relay_child(&event) {
                        on_child_event(&rt, child).await;
                    }
                    on_event(&rt, &notices, &mut children, event).await
                }
                Err(RecvError::Lagged(missed)) => resync(&rt, &mut children, missed).await,
                Err(RecvError::Closed) => return,
            }
            if !children.exited.is_empty() {
                notices.drop_exited(&mut children.exited, || events.is_empty());
            }
        }
    })
}

/// Any event of `child` may have ended its asks.
async fn on_child_event(rt: &HyprlayerRuntime, child: &str) {
    settle_relays(rt, child).await;
    if let Some(spawner) = rt.child_notices.unwatch(child) {
        withdraw_dead_relays(rt, &spawner).await;
    }
}

async fn on_event(
    rt: &HyprlayerRuntime,
    notices: &ChildNotices,
    children: &mut Children,
    event: RuntimeEvent,
) {
    match event {
        RuntimeEvent::SessionLifecycle {
            session_id, state, ..
        } => match state {
            SessionState::AwaitingPermission => notice_asks(rt, children, &session_id).await,
            SessionState::AwaitingQuestion => {
                notice_asks(rt, children, &session_id).await;
                withdraw_dead_relays(rt, &session_id).await;
            }
            SessionState::Completed
            | SessionState::Interrupted
            | SessionState::Killed
            | SessionState::SpawnFailed
            | SessionState::Crashed => {
                notices.drop_sent_followup(&session_id);
                forget_closed_asks(rt, children, &session_id).await;
                children.exited.insert(session_id);
            }
            SessionState::Starting | SessionState::Running | SessionState::Idle => {}
        },
        RuntimeEvent::SessionRevised {
            session_id,
            working: true,
            ..
        } => notices.followup_opened(&session_id),
        RuntimeEvent::PtyAgentChanged {
            terminal_id,
            state: PtyAgentState::Exited,
            ..
        } => {
            children.exited.insert(terminal_id);
        }
        RuntimeEvent::SessionRevised {
            session_id,
            working: false,
            at,
            closed_turn,
            ..
        } => {
            forget_closed_asks(rt, children, &session_id).await;
            let Some(turn) = closed_turn else {
                return;
            };
            let end = match notices.take_halt(&session_id, turn) {
                true => Err(Unsent::CutBySpawner),
                false => Ok((at, turn)),
            };
            let (end, passed) = notices.hold_turn_end(&session_id, end);
            if let Some((_, first)) = passed {
                log_unsent(rt, &session_id, first, Unsent::LaterTurnEnded).await;
            }
            match end {
                Ok((at, turn)) => notice_turn_end(rt, notices, &session_id, at, turn).await,
                Err(why) => log_unsent(rt, &session_id, turn, why).await,
            }
        }
        _ => {}
    }
}

/// The child whose asks an event may have settled.
fn relay_child(event: &RuntimeEvent) -> Option<&str> {
    match event {
        RuntimeEvent::PtyAgentChanged { terminal_id, .. } => Some(terminal_id),
        RuntimeEvent::SessionLifecycle { session_id, .. }
        | RuntimeEvent::SessionRevised { session_id, .. } => Some(session_id),
        _ => None,
    }
}

/// After a lag: a child left asking gets its unnoticed asks; turn ends missed are let go.
async fn resync(rt: &HyprlayerRuntime, children: &mut Children, missed: u64) {
    for child in rt.child_notices.relayed_children() {
        settle_relays(rt, &child).await;
    }
    rt.child_notices.closes_lost();
    let Ok(active) = rt.sessions().list_active().await else {
        return;
    };
    if active.iter().any(|a| spawned(rt, &a.session)) {
        tracing::warn!("child notices: {missed} events missed; a turn end among them is not told");
    }
    let live: HashSet<String> = active.into_iter().map(|a| a.session.id).collect();
    children.noticed.retain(|id, _| live.contains(id));
    let alive = |child: &str| {
        live.contains(child)
            || rt
                .pty_agents
                .snapshot(child)
                .is_some_and(|now| now.agent.state != PtyAgentState::Exited)
    };
    let told = rt.child_notices.children_told().into_iter();
    children.exited.extend(told.filter(|child| !alive(child)));
    for id in live {
        notice_asks(rt, children, &id).await;
        withdraw_dead_relays(rt, &id).await;
    }
}

async fn forget_closed_asks(rt: &HyprlayerRuntime, children: &mut Children, id: &str) {
    let Some(noticed) = children.noticed.get_mut(id) else {
        return;
    };
    match rt.agent_control().open_session_prompts(id).await {
        Ok(open) => noticed.retain(|ask| open.iter().any(|p| request_id(p) == ask)),
        Err(e) => return tracing::warn!("session {id}: its asks are unreadable: {e}"),
    }
    if noticed.is_empty() {
        children.noticed.remove(id);
    }
}

async fn notice_asks(rt: &HyprlayerRuntime, children: &mut Children, id: &str) {
    let Some((spawner, project, label)) = session_spawner(rt, id).await else {
        return;
    };
    let prompts = match rt.agent_control().open_session_prompts(id).await {
        Ok(prompts) => prompts,
        Err(e) => return tracing::warn!("session {id}: its asks are unreadable: {e}"),
    };
    if prompts.is_empty() {
        return;
    }
    let noticed = children.noticed.entry(id.to_string()).or_default();
    let fresh: Vec<PendingPrompt> = prompts
        .into_iter()
        .filter(|p| noticed.insert(request_id(p).to_string()))
        .collect();
    for prompt in &fresh {
        tell_ask(rt, &spawner, &project, &label, id, prompt);
    }
}

fn tell_ask(
    rt: &HyprlayerRuntime,
    spawner: &AgentCaller,
    project: &str,
    label: &str,
    id: &str,
    prompt: &PendingPrompt,
) {
    let guard = NoticeGuard::SessionPrompt {
        session_id: id.to_string(),
        request_id: request_id(prompt).to_string(),
    };
    let text = notice(label, "session", id, &session_ask(prompt));
    rt.agent_control().notify_spawner_guarded(
        spawner.clone(),
        project.to_string(),
        text,
        Some(guard),
        Some(rt.child_notices.line_up(id)),
    );
}

// WHY: the Lead before it was told of these, and a new conversation has none of what that one read.
pub(super) async fn tell_open_asks(rt: &HyprlayerRuntime, lead: &str) {
    let (db, id) = (rt.db.clone(), lead.to_string());
    let held = super::blocking(move || db.held_messages(&id))
        .await
        .unwrap_or_default();
    let waits = |part: &str| held.iter().any(|h| h.text.contains(part));
    let active = rt.sessions().list_active().await.unwrap_or_default();
    let children = (active.iter()).filter(|a| a.session.spawn_parent() == Some(lead));
    for child in children.map(|a| a.session.id.as_str()) {
        let Some((spawner, project, label)) = session_spawner(rt, child).await else {
            continue;
        };
        let prompts = (rt.agent_control().open_session_prompts(child).await).unwrap_or_default();
        for prompt in prompts.iter().filter(|p| !waits(request_id(p))) {
            tell_ask(rt, &spawner, &project, &label, child, prompt);
        }
    }
    for terminal in rt.agent_links.children_of(lead) {
        if !waits(&terminal) {
            on_pty_ask(rt, &terminal, None);
        }
    }
}

pub(crate) async fn notify_stopped_not_resumed(
    rt: &HyprlayerRuntime,
    id: &str,
    stopped_sessions: &HashSet<String>,
) {
    let Some((spawner, project, label)) = session_spawner(rt, id).await else {
        return;
    };
    if spawner_stayed_stopped(rt, &spawner, stopped_sessions).await {
        tracing::info!(
            "session {id}: stopped, not resumed; no notice for {} (stayed stopped)",
            spawner.id()
        );
        return;
    }
    let text = notice(&label, "session", id, "was stopped, not resumed.");
    tracing::info!(
        "session {id}: stopped, not resumed; notice raised for {}",
        spawner.id()
    );
    rt.agent_control().notify_spawner_guarded(
        spawner,
        project,
        text,
        None,
        Some(rt.child_notices.line_up(id)),
    );
}

async fn spawner_stayed_stopped(
    rt: &HyprlayerRuntime,
    spawner: &AgentCaller,
    stopped_sessions: &HashSet<String>,
) -> bool {
    match spawner {
        AgentCaller::Terminal { terminal_id } => rt.pty_agents.snapshot(terminal_id).is_none(),
        AgentCaller::Session { session_id } => {
            if stopped_sessions.contains(session_id) {
                return true;
            }
            if rt.sessions().is_live(session_id).await {
                return false;
            }
            let (db, sid) = (rt.db.clone(), session_id.clone());
            if super::blocking(move || db.session_person_stopped(&sid))
                .await
                .unwrap_or(false)
            {
                return true;
            }
            let Ok(Some(session)) = rt.sessions().get(session_id).await else {
                return false;
            };
            let Ok(log) = rt.sessions().log(session_id).await else {
                return false;
            };
            crate::runtime::sessions::wake::stop_stands(session.harness, &log)
        }
    }
}

pub(crate) async fn followup_settled(rt: &HyprlayerRuntime, child: &str, sent: bool) {
    let notices = &rt.child_notices;
    match notices.settle_followup(child, sent) {
        Some((at, turn)) if !sent => notice_turn_end(rt, notices, child, at, turn).await,
        Some((_, turn)) => log_unsent(rt, child, turn, Unsent::FollowupSent).await,
        None => {}
    }
}

fn spawned(rt: &HyprlayerRuntime, session: &Session) -> bool {
    session.spawn_parent().is_some() || rt.agent_links.get(&session.id).is_some()
}

async fn has_spawner(rt: &HyprlayerRuntime, id: &str) -> bool {
    matches!(rt.sessions().get(id).await, Ok(Some(session)) if spawned(rt, &session))
}

async fn log_unsent(rt: &HyprlayerRuntime, id: &str, turn: f64, why: Unsent) {
    if has_spawner(rt, id).await {
        tracing::info!("session {id}: turn {turn} ended, no notice: {why}");
    }
}

/// `turn` is when the turn that ended at `at` opened.
async fn notice_turn_end(
    rt: &HyprlayerRuntime,
    notices: &ChildNotices,
    id: &str,
    at: f64,
    turn: f64,
) {
    let Some((spawner, project, label)) = session_spawner(rt, id).await else {
        return;
    };
    let (body, guard) = match turn_report(rt, notices, id, &spawner, at, turn).await {
        Ok(report) => report,
        Err(why) => return tracing::info!("session {id}: turn {turn} ended, no notice: {why}"),
    };
    let text = notice(&label, "session", id, &body);
    tracing::info!(
        "session {id}: turn {turn} ended, notice raised for {}",
        spawner.id()
    );
    rt.agent_control().notify_spawner_guarded(
        spawner,
        project,
        text,
        Some(guard),
        Some(notices.line_up(id)),
    );
}

async fn turn_report(
    rt: &HyprlayerRuntime,
    notices: &ChildNotices,
    id: &str,
    spawner: &AgentCaller,
    at: f64,
    turn: f64,
) -> Result<(String, NoticeGuard), Unsent> {
    if let Some(why) = notices.heard(id, spawner.id(), ChildTurn::Opened(turn)) {
        return Err(why);
    }
    let sessions = rt.sessions();
    let goal_running = matches!(sessions.get(id).await, Ok(Some(s)) if s.goal.as_ref().is_some_and(|g| g.status == GoalStatus::Running));
    let log = sessions.log(id).await.unwrap_or_else(|e| {
        tracing::warn!("session {id}: its turn is unreadable: {e}");
        Vec::new()
    });
    if goal_running {
        return Err(Unsent::GoalRunning);
    }
    let open = open_background_tasks(&log).len();
    if open > 0 {
        return Err(Unsent::TasksOpen(open));
    }
    match cut_asks(&log, at) {
        // on_child_event settled this event's relays first: a relayed ask's end is told there.
        Some((outcome, asks)) => {
            let asks: Vec<RelayedAsk> = asks
                .into_iter()
                .map(|request_id| RelayedAsk::Session {
                    session_id: id.to_string(),
                    request_id,
                })
                .collect();
            if !notices.claim_ends(&asks) {
                return Err(Unsent::AskEndTold);
            }
            let ask = asks[0].clone();
            Ok((outcome.body().to_string(), NoticeGuard::AskSettled { ask }))
        }
        None => ended_turn(&log, at)
            .map(|reply| {
                (
                    turn_end(reply),
                    NoticeGuard::SessionIdle {
                        session_id: id.to_string(),
                        spawner_id: spawner.id().to_string(),
                        turn,
                    },
                )
            })
            .ok_or(Unsent::NothingRan),
    }
}

/// How an ask stands in its session's log.
enum AskEnd {
    Open,
    Answered,
    /// The harness withdrew it, as an interrupt does, and its turn has yet to close.
    Withdrawn,
    /// Its turn closed with it unanswered.
    Closed(Settled),
}

fn ask_end(log: &[SessionLogEntry], wanted: &str) -> AskEnd {
    let Some(asked) = log.iter().position(|e| asked_id(&e.event) == Some(wanted)) else {
        return AskEnd::Open;
    };
    log[asked + 1..]
        .iter()
        .try_fold(AskEnd::Open, |end, entry| match &entry.event {
            SessionEvent::PermissionResolved {
                request_id,
                withdrawn: true,
                ..
            }
            | SessionEvent::QuestionAnswered {
                request_id,
                withdrawn: true,
                ..
            } if request_id == wanted => Ok(AskEnd::Withdrawn),
            // An interrupt writes the rejection a deny elsewhere does, so only a run proves one.
            SessionEvent::PermissionResolved {
                request_id,
                allow: false,
                ..
            } if request_id == wanted && matches!(end, AskEnd::Withdrawn) => Ok(end),
            SessionEvent::PermissionResolved { request_id, .. }
            | SessionEvent::QuestionAnswered { request_id, .. }
                if request_id == wanted =>
            {
                Err(AskEnd::Answered)
            }
            event => match closed_by(event) {
                Some(outcome) => Err(AskEnd::Closed(outcome)),
                None => Ok(end),
            },
        })
        .unwrap_or_else(|end| end)
}

/// How a turn-closing entry ends the asks it leaves open.
fn closed_by(event: &SessionEvent) -> Option<Settled> {
    match event {
        SessionEvent::Exited { .. } => Some(Settled::ChildGone),
        SessionEvent::TurnDone { .. } => Some(Settled::Cut),
        _ => None,
    }
}

fn asked_id(event: &SessionEvent) -> Option<&str> {
    match event {
        SessionEvent::PermissionAsk { request_id, .. }
        | SessionEvent::QuestionAsk { request_id, .. } => Some(request_id),
        _ => None,
    }
}

/// The asks the turn that had ended by `at` closed unanswered (left open, or withdrawn by its
/// cut), and how: they, not the turn's reply, are what its end tells the spawner.
fn cut_asks(log: &[SessionLogEntry], at: f64) -> Option<(Settled, Vec<String>)> {
    let end = log
        .iter()
        .rposition(|e| e.created_at <= at && closed_by(&e.event).is_some())?;
    let start = log[..end]
        .iter()
        .rposition(|e| {
            closed_by(&e.event).is_some() || matches!(e.event, SessionEvent::Relaunched { .. })
        })
        .map_or(0, |boundary| boundary + 1);
    let asks: Vec<String> = log[start..end]
        .iter()
        .filter_map(|e| asked_id(&e.event))
        .filter(|id| matches!(ask_end(&log[start..=end], id), AskEnd::Closed(_)))
        .map(str::to_string)
        .collect();
    let outcome = closed_by(&log[end].event)?;
    (!asks.is_empty()).then_some((outcome, asks))
}

/// The reply of the turn that had ended by `at`: a queued message may have opened the next one
/// since, and one sent mid-turn splits it. `None` when no turn ran, as claude ends an empty one
/// while it resumes, before it takes anything in.
fn ended_turn(log: &[SessionLogEntry], at: f64) -> Option<Option<&str>> {
    let ends = |entry: &SessionLogEntry| {
        matches!(
            entry.event,
            SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
        )
    };
    let Some(end) = log.iter().rposition(|e| e.created_at <= at && ends(e)) else {
        return Some(None);
    };
    let start = log[..end]
        .iter()
        .rposition(|e| ends(e) || matches!(e.event, SessionEvent::Relaunched { .. }))
        .map_or(0, |boundary| boundary + 1);
    let turn = &log[start..end];
    let reply = turn.iter().rev().find_map(|entry| match &entry.event {
        SessionEvent::AssistantText {
            text,
            parent_id: None,
            ..
        } => Some(text.as_str()),
        _ => None,
    });
    let ran = reply.is_some()
        || turn
            .iter()
            .any(|e| matches!(e.event, SessionEvent::ToolUse { .. }));
    let empty = matches!(
        log[end].event,
        SessionEvent::TurnDone {
            num_turns: Some(0),
            ..
        }
    );
    (ran || !empty).then_some(reply)
}

/// The agent that spawned session `id`, its project, and the child's label.
async fn session_spawner(rt: &HyprlayerRuntime, id: &str) -> Option<(AgentCaller, String, String)> {
    let session = rt.sessions().get(id).await.ok().flatten()?;
    let spawner = match session.spawn_parent() {
        Some(parent) => AgentCaller::Session {
            session_id: parent.to_string(),
        },
        None => rt.agent_links.get(id)?.parent,
    };
    let spawner = hearer(rt, spawner).await;
    let project = rt
        .workstreams()
        .find(&session.workstream_id)
        .await
        .inspect_err(|e| tracing::warn!("session {id}: its spawner can't be told of it: {e}"))
        .ok()?
        .project_path;
    Some((spawner, project, session_label(&session)))
}

/// Who hears a child's notices: its spawner, or the Lead that leads in place of a spawner
/// Lead that no longer does.
async fn hearer(rt: &HyprlayerRuntime, spawner: AgentCaller) -> AgentCaller {
    match rt.agent_control().lead_heir(&spawner).await {
        Ok(heir) => heir.unwrap_or(spawner),
        Err(e) => {
            tracing::warn!(
                "{}: who leads in its place is unreadable: {e}",
                spawner.id()
            );
            spawner
        }
    }
}

pub(crate) fn on_pty_ask(
    rt: &HyprlayerRuntime,
    terminal_id: &str,
    tool: Option<(String, Option<String>)>,
) {
    let Some(link) = rt.agent_links.get(terminal_id) else {
        return;
    };
    let Some(now) = rt.pty_agents.snapshot(terminal_id) else {
        return;
    };
    if !asking(now.agent.state) {
        return;
    }
    let Some(handle) = rt.handle.upgrade() else {
        return;
    };
    let place = rt.child_notices.line_up(terminal_id);
    let (terminal_id, spawner) = (terminal_id.to_string(), link.parent);
    tokio::spawn(async move {
        let spawner = hearer(&handle, spawner).await;
        let label = now
            .agent
            .title
            .clone()
            .unwrap_or_else(|| now.agent.engine_id.clone());
        let (body, guard) = pty_ask(&now, tool).await;
        if !guard.still_valid(&handle).await {
            return;
        }
        let Ok(workstream) = handle.workstreams().find(&now.agent.workstream_id).await else {
            return;
        };
        let text = notice(&label, "terminal", &terminal_id, &body);
        handle.agent_control().notify_spawner_guarded(
            spawner,
            workstream.project_path,
            text,
            Some(guard),
            Some(place),
        );
    });
}

/// A PTY child's hook signal, folded already: a new ask, or a `Stop` ending its turn.
pub(crate) fn on_pty_signal(
    rt: &HyprlayerRuntime,
    terminal_id: &str,
    before: PtyAgentState,
    signal: &AgentSignal,
) {
    let Some(link) = rt.agent_links.get(terminal_id) else {
        return;
    };
    let Some(now) = rt.pty_agents.snapshot(terminal_id) else {
        return;
    };
    let asked = !asking(before) && asking(now.agent.state);
    if asked {
        let tool = signal
            .tool_name
            .clone()
            .map(|name| (name, signal.tool_target.clone()));
        on_pty_ask(rt, terminal_id, tool);
        return;
    }
    let ended = signal.event == "Stop"
        && before != PtyAgentState::Idle
        && now.agent.state == PtyAgentState::Idle;
    let awaited = || {
        rt.child_notices
            .awaited(terminal_id, link.parent.id(), ChildTurn::Count(now.turn))
    };
    if !ended || awaited() {
        return;
    }
    let Some(handle) = rt.handle.upgrade() else {
        return;
    };
    let place = rt.child_notices.line_up(terminal_id);
    let (terminal_id, spawner) = (terminal_id.to_string(), link.parent);
    tokio::spawn(async move {
        let spawner = hearer(&handle, spawner).await;
        let label = now
            .agent
            .title
            .clone()
            .unwrap_or_else(|| now.agent.engine_id.clone());
        let (body, guard) = (
            turn_end(
                now.agent
                    .last_reply
                    .as_deref()
                    .filter(|_| !now.agent.last_reply_stale),
            ),
            NoticeGuard::PtyIdle {
                terminal_id: terminal_id.clone(),
                spawner_id: spawner.id().to_string(),
                turn: now.turn,
            },
        );
        if !guard.still_valid(&handle).await {
            return;
        }
        let Ok(workstream) = handle.workstreams().find(&now.agent.workstream_id).await else {
            return;
        };
        let text = notice(&label, "terminal", &terminal_id, &body);
        handle.agent_control().notify_spawner_guarded(
            spawner,
            workstream.project_path,
            text,
            Some(guard),
            Some(place),
        );
    });
}

/// What an agent does to a session it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    Interrupt,
    Kill,
}

/// How a relayed ask ended without its spawner's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settled {
    Answered,
    /// The child exited or was killed with its ask still open.
    ChildGone,
    /// Its turn was stopped with the ask still open.
    Cut,
}

impl Settled {
    fn body(self) -> &'static str {
        match self {
            Settled::Answered => {
                "was answered in its own tab. Drop any relay of that ask; there is nothing left to answer."
            }
            Settled::ChildGone => {
                "exited before its ask was answered. Drop any relay of that ask; there is nothing left to answer."
            }
            Settled::Cut => {
                "was stopped before its ask was answered. Drop any relay of that ask; there is nothing left to answer."
            }
        }
    }

    fn withdrawal(self, label: &str) -> String {
        let label = notice_label(label);
        match self {
            Settled::Answered => {
                format!(
                    "\"{label}\" was answered in its own tab, so hyprlayer withdrew this question."
                )
            }
            Settled::ChildGone => format!(
                "\"{label}\" exited before its ask was answered, so hyprlayer withdrew this question."
            ),
            Settled::Cut => format!(
                "\"{label}\" was stopped before its ask was answered, so hyprlayer withdrew this question."
            ),
        }
    }
}

/// The child as a notice names it.
struct Asker {
    label: String,
    kind: &'static str,
}

/// `None` while the ask is still open.
async fn settled(rt: &HyprlayerRuntime, ask: &RelayedAsk) -> Option<(Settled, Asker)> {
    match ask {
        RelayedAsk::Pty { terminal_id, ask } => {
            let snapshot = rt.pty_agents.snapshot(terminal_id);
            let outcome = match &snapshot {
                None => Settled::ChildGone,
                Some(now) if now.agent.state == PtyAgentState::Exited => Settled::ChildGone,
                Some(now) if asking(now.agent.state) && now.ask == *ask => return None,
                Some(_) => Settled::Answered,
            };
            let label = snapshot
                .map(|now| now.agent.title.unwrap_or(now.agent.engine_id))
                .unwrap_or_else(|| terminal_id.clone());
            Some((
                outcome,
                Asker {
                    label,
                    kind: "terminal",
                },
            ))
        }
        RelayedAsk::Session {
            session_id,
            request_id: wanted,
        } => {
            let log = match rt.sessions().log(session_id).await {
                Ok(log) => log,
                Err(e) => {
                    tracing::warn!("session {session_id}: its asks are unreadable: {e}");
                    return None;
                }
            };
            let outcome = match ask_end(&log, wanted) {
                AskEnd::Answered => Settled::Answered,
                AskEnd::Closed(outcome) => outcome,
                end => match rt.sessions().is_live(session_id).await {
                    false => Settled::ChildGone,
                    // The close of its turn tells it: the turn end and the settle are one notice.
                    true if matches!(end, AskEnd::Withdrawn) => return None,
                    true => match rt.agent_control().open_session_prompts(session_id).await {
                        Err(e) => {
                            tracing::warn!("session {session_id}: its asks are unreadable: {e}");
                            return None;
                        }
                        Ok(open) if open.iter().any(|p| request_id(p) == wanted) => return None,
                        Ok(_) => Settled::Answered,
                    },
                },
            };
            let label = match rt.sessions().get(session_id).await {
                Ok(Some(session)) => session_label(&session),
                _ => session_id.clone(),
            };
            Some((
                outcome,
                Asker {
                    label,
                    kind: "session",
                },
            ))
        }
    }
}

/// Tells each spawner whose relayed ask from `child` ended without its answer, once.
pub(crate) async fn settle_relays(rt: &HyprlayerRuntime, child: &str) {
    for ask in rt.child_notices.relays_of(child) {
        let Some((outcome, asker)) = settled(rt, &ask).await else {
            continue;
        };
        let Some(relay) = rt.child_notices.settle_relay(&ask) else {
            continue;
        };
        tell_settled(rt, ask, relay, outcome, &asker).await;
    }
}

/// Tells the spawner of a settled ask, by withdrawing its relay question or with a notice. The
/// waiter's settle runs beside the worker, so another path may have told it already.
async fn tell_settled(
    rt: &HyprlayerRuntime,
    ask: RelayedAsk,
    relay: Relay,
    outcome: Settled,
    asker: &Asker,
) {
    let questions = match &relay.spawner {
        AgentCaller::Session { session_id } => relay_questions(rt, session_id, ask.child()).await,
        _ => None,
    };
    // The source names the child, not the ask: a child asking again may be what it relays.
    let asks_again = match &questions {
        Some(_) => asks_over(rt, ask.child()).await.is_none(),
        None => false,
    };
    let notices = &rt.child_notices;
    // Nothing between this check and the withdrawal awaits.
    if !notices.unread_settle(&ask) {
        return;
    }
    match questions {
        Some(open) if asks_again => notices.watch(ask.child(), &open.spawner),
        Some(open) => {
            if open.withdraw(&outcome.withdrawal(&asker.label)) {
                return notices.read_settle(&ask);
            }
        }
        None => {}
    }
    let text = notice(&asker.label, asker.kind, ask.child(), outcome.body());
    let place = notices.line_up(ask.child());
    rt.agent_control().notify_spawner_guarded(
        relay.spawner,
        relay.project,
        text,
        Some(NoticeGuard::AskSettled { ask }),
        Some(place),
    );
}

/// The child whose ask a spawner's question relays to the user, from the source it gave it.
fn relayed_child(source: &str) -> Option<&str> {
    source
        .split_once(':')
        .filter(|(kind, _)| kind.trim() == "relay")
        .map(|(_, id)| id.trim())
}

fn relays(source: &str, child: &str) -> bool {
    relayed_child(source) == Some(child)
}

/// How `child`'s asks ended, and its label; `None` while it still asks, or when it is unknown.
async fn asks_over(rt: &HyprlayerRuntime, child: &str) -> Option<(Settled, String)> {
    if let Some(now) = rt.pty_agents.snapshot(child) {
        let outcome = match now.agent.state {
            PtyAgentState::Exited => Settled::ChildGone,
            state if asking(state) => return None,
            _ => Settled::Answered,
        };
        return Some((outcome, now.agent.title.unwrap_or(now.agent.engine_id)));
    }
    let session = rt.sessions().get(child).await.ok().flatten()?;
    let outcome = match rt.sessions().is_live(child).await {
        false => Settled::ChildGone,
        true => match rt.agent_control().open_session_prompts(child).await {
            Ok(open) if open.is_empty() => Settled::Answered,
            _ => return None,
        },
    };
    Some((outcome, session_label(&session)))
}

/// Session `spawner` raised questions relaying asks that had already ended, after their settle
/// was told: no settle is left to withdraw them, so they go now, and the notice is spent. A
/// child asking again keeps its question until its next event: the source names the child, not
/// the ask.
async fn withdraw_dead_relays(rt: &HyprlayerRuntime, spawner: &str) {
    let Some(driver) = rt.sessions().live_driver(spawner).await else {
        return;
    };
    let Ok(open) = rt.agent_control().open_session_prompts(spawner).await else {
        return;
    };
    let children: HashSet<String> = open
        .iter()
        .filter_map(|prompt| match prompt {
            PendingPrompt::Question { request_id, .. } => driver.question_source(request_id),
            PendingPrompt::Permission { .. } => None,
        })
        .filter_map(|source| relayed_child(&source).map(str::to_string))
        .filter(|child| rt.child_notices.relays_of(child).is_empty())
        .collect();
    for child in children {
        let Some((outcome, label)) = asks_over(rt, &child).await else {
            rt.child_notices.watch(&child, spawner);
            continue;
        };
        if withdraw_relayed_questions(rt, spawner, &child, &outcome.withdrawal(&label)).await {
            rt.child_notices.read_settles(&child);
        }
    }
}

/// Answers the spawner's own open questions that relay `child`'s ask, so they stop waiting on the
/// user and leave its dock. False when it had none.
async fn withdraw_relayed_questions(
    rt: &HyprlayerRuntime,
    spawner: &str,
    child: &str,
    answer: &str,
) -> bool {
    relay_questions(rt, spawner, child)
        .await
        .is_some_and(|open| open.withdraw(answer))
}

/// Session `spawner`'s open questions relaying `child`'s ask; `None` when it has none.
async fn relay_questions(
    rt: &HyprlayerRuntime,
    spawner: &str,
    child: &str,
) -> Option<RelayQuestions> {
    let driver = rt.sessions().live_driver(spawner).await?;
    let open = rt
        .agent_control()
        .open_session_prompts(spawner)
        .await
        .ok()?;
    let questions: Vec<_> = open
        .into_iter()
        .filter_map(|prompt| match prompt {
            PendingPrompt::Question {
                request_id,
                questions,
            } => driver
                .question_source(&request_id)
                .is_some_and(|source| relays(&source, child))
                .then_some((request_id, questions)),
            PendingPrompt::Permission { .. } => None,
        })
        .collect();
    (!questions.is_empty()).then(|| RelayQuestions {
        spawner: spawner.to_string(),
        child: child.to_string(),
        driver,
        questions,
    })
}

struct RelayQuestions {
    spawner: String,
    child: String,
    driver: Arc<dyn AgentDriver>,
    questions: Vec<(String, Vec<Question>)>,
}

impl RelayQuestions {
    /// True when it answered one; another withdrawal may have answered them first.
    fn withdraw(self, answer: &str) -> bool {
        let RelayQuestions {
            spawner,
            child,
            driver,
            questions,
        } = self;
        questions
            .into_iter()
            .map(|(request_id, questions)| {
                let answers = QuestionAnswers(
                    questions
                        .into_iter()
                        .map(|q| (q.question, answer.to_string()))
                        .collect(),
                );
                let taken = driver.reply_as(&request_id, AskReply::Answers(answers), author());
                if let Err(e) = &taken {
                    tracing::warn!("session {spawner}: its relay of {child} stays open: {e}");
                }
                matches!(taken, Ok(AskTaken::Answered))
            })
            .filter(|withdrawn| *withdrawn)
            .count()
            > 0
    }
}

impl AgentControlService<'_> {
    /// `caller` is stopping `child`, a session or a terminal. Only its spawner settles its asks by
    /// that: another agent's stop leaves the spawner's relays to close when the asks end. True
    /// when `caller` is the spawner.
    pub async fn halting(&self, child: &str, caller: &AgentCaller) -> bool {
        let rt = self.runtime;
        let spawner = match session_spawner(rt, child).await {
            Some((spawner, ..)) => Some(spawner),
            None => rt.agent_links.get(child).map(|link| link.parent),
        };
        let by_spawner = spawner.as_ref() == Some(caller);
        if by_spawner {
            rt.child_notices.forget(child);
        }
        by_spawner
    }

    /// An agent interrupts or kills session `child`. When it is the spawner, the turn it cuts off
    /// sends no "finished its turn" notice on top of the outcome it gets: the session's actor
    /// marks that turn as it cuts it, so no turn ending or starting in between is mistaken for it.
    pub async fn cut(&self, caller: &AgentCaller, child: &str, cut: Cut) -> Result<()> {
        let rt = self.runtime;
        let on_cut = self.halting(child, caller).await.then(|| {
            let (notices, child) = (rt.child_notices.clone(), child.to_string());
            Box::new(move |turn| notices.halt(&child, turn)) as OnCut
        });
        let sessions = rt.sessions();
        match cut {
            Cut::Interrupt => sessions
                .interrupt_marking(child, CutBy::Agent, on_cut)
                .await
                .map(|_| ()),
            Cut::Kill => sessions.kill_marking(child, on_cut).await,
        }
    }

    /// The person closed session `child`'s tab and it runs on unseen: its spawner's questions
    /// relaying its asks are withdrawn, so none waits on the user for an ask no tab shows.
    pub async fn withdraw_relays(&self, child: &str) {
        let rt = self.runtime;
        let Some((
            AgentCaller::Session {
                session_id: spawner,
            },
            _,
            label,
        )) = session_spawner(rt, child).await
        else {
            return;
        };
        let answer = format!(
            "The tab of \"{}\" was closed, so hyprlayer withdrew this question. The agent keeps running with its ask open; don't relay it again.",
            notice_label(&label)
        );
        if withdraw_relayed_questions(rt, &spawner, child, &answer).await {
            rt.child_notices.forget(child);
        }
    }

    /// Runs the spawner's own answer to `ask`, which owes it no notice unless the answer fails.
    pub(super) async fn answering<T>(
        &self,
        ask: RelayedAsk,
        answer: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let notices = &self.runtime.child_notices;
        let relay = notices.take_relay(&ask);
        let answered = answer.await;
        // A refusal can mean a stale prompt id while the child still asks, so the relay goes back
        // and only an ask that really ended is dropped.
        if let Err(e) = &answered {
            if let Some(relay) = relay {
                notices.put_back(ask.clone(), relay);
                settle_relays(self.runtime, ask.child()).await;
            }
            if matches!(e, CoreError::PromptAnswered { .. }) {
                notices.read_settles(ask.child());
                notices.end_told(ask);
            }
        }
        answered
    }
}

fn notice_label(label: &str) -> String {
    label
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

fn notice(label: &str, kind: &str, id: &str, body: &str) -> String {
    let label = notice_label(label);
    format!("[from hyprlayer]\n\nYour agent \"{label}\" ({kind} {id}) {body}")
}

/// The child wrote this text: a line of it can't pass for a hyprlayer or agent header.
fn defanged(text: &str) -> String {
    text.lines()
        .map(|line| match line.trim_start().starts_with("[from ") {
            true => format!("> {line}"),
            false => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Command or screen text as a Markdown code block, behind a fence longer than any backtick run in
/// it so that none of it can close the block.
pub(super) fn fenced(lang: &str, text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}", defanged(text))
}

fn tool_block(tool: &str, input: &str) -> String {
    fenced(if tool == "Bash" { "bash" } else { "" }, input)
}

fn turn_end(reply: Option<&str>) -> String {
    match reply.map(str::trim).filter(|r| !r.is_empty()) {
        Some(reply) => {
            let reply = defanged(reply);
            let cut: String = reply.chars().take(REPLY_CHARS).collect();
            let more = if cut.len() < reply.len() { "…" } else { "" };
            format!("finished its turn. Its report:\n\n{cut}{more}")
        }
        None => "finished its turn with no reply.".to_string(),
    }
}

fn session_ask(prompt: &PendingPrompt) -> String {
    match prompt {
        PendingPrompt::Permission {
            request_id,
            tool,
            input,
        } => format!(
            "asks permission to run {tool}:\n\n{}\n\nAnswer with answer_prompt (request_id {request_id}), or relay it to the user.",
            tool_block(tool, &tool_input(input))
        ),
        PendingPrompt::Question {
            request_id,
            questions,
        } => {
            let asked: Vec<String> = questions
                .iter()
                .map(|q| {
                    let options: Vec<String> = q
                        .options
                        .iter()
                        .map(|o| match o.description.is_empty() {
                            true => o.label.clone(),
                            false => format!("{} ({})", o.label, o.description),
                        })
                        .collect();
                    defanged(&format!("- {} Options: {}", q.question, options.join(", ")))
                })
                .collect();
            format!(
                "asks a question:\n{}\n\nAnswer with answer_question (request_id {request_id}), or relay it to the user.",
                asked.join("\n")
            )
        }
    }
}

/// A Bash ask names its command; any other tool's input goes as is.
fn tool_input(input: &str) -> String {
    serde_json::from_str::<serde_json::Value>(input)
        .ok()
        .and_then(|v| {
            v.get("command")
                .and_then(|c| c.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| input.to_string())
}

/// A hooked claude's prompt as its screen shows it, else what the hook named.
async fn pty_ask(
    now: &PtySnapshot,
    tool: Option<(String, Option<String>)>,
) -> (String, NoticeGuard) {
    match shown_prompt(now).await {
        Ok(prompt) => {
            let options: Vec<String> = prompt
                .options
                .iter()
                .map(|o| format!("{}. {}", o.number, o.label))
                .collect();
            let guard = NoticeGuard::PtyAsking {
                terminal_id: now.agent.terminal_id.clone(),
                ask: Some(now.ask),
            };
            let body = format!(
                "is asking:\n\n{}\n\nOptions: {}\n\nAnswer with answer_prompt (prompt_id {}), or relay it to the user.",
                fenced("", &prompt.text),
                defanged(&options.join(" · ")),
                prompt.prompt_id
            );
            (body, guard)
        }
        Err(_) => (
            unshown_ask(tool),
            NoticeGuard::PtyAsking {
                terminal_id: now.agent.terminal_id.clone(),
                ask: Some(now.ask),
            },
        ),
    }
}

/// What the hook named, for a prompt the screen doesn't show.
fn unshown_ask(tool: Option<(String, Option<String>)>) -> String {
    match tool {
        Some((tool, Some(target))) => format!(
            "is waiting on a permission prompt for {tool}:\n\n{}\n\nLook with read_terminal, or relay it to the user.",
            tool_block(&tool, &target)
        ),
        Some((tool, None)) => format!(
            "is waiting on a permission prompt for {tool}. Look with read_terminal, or relay it to the user."
        ),
        None => {
            "is waiting on a prompt. Look with read_terminal, or relay it to the user.".to_string()
        }
    }
}

fn request_id(prompt: &PendingPrompt) -> &str {
    match prompt {
        PendingPrompt::Permission { request_id, .. }
        | PendingPrompt::Question { request_id, .. } => request_id,
    }
}
