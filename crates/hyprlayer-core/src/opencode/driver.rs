//! One hyprlayer session on the shared OpenCode 2 server.
//!
//! A message goes to OpenCode's inbox under this driver's own `msg_` id. OpenCode reports when
//! its run reads it (`session.inbox.delivered`) and when the run ends
//! (`session.execution.succeeded|failed|interrupted`), so a turn ends on the end of the run that
//! read one of its messages. A message sent while a turn runs is steered into that run; its echo
//! waits for the delivery, and a stop that withdraws it first hands it back.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc, watch};

use crate::agent::{AgentDriver, AskReply, AskTaken, KillFlag, UsageSoFar, declined_message};
use crate::claude::{ExitOutcome, SessionEvent};
use crate::error::Result as CoreResult;
use crate::models::Harness;
use crate::models::session::{ClientRef, QuestionAnswers};
use crate::opencode::runtime::{OpenCodeServer, now_ms};
use crate::opencode::translate::{
    OcEvent, Outcome, Translator, failure_text, form_answer, form_ask, form_fields, permission_ask,
};
use crate::slash::{self, Protocol};

const EVENT_CAP: usize = 1024;
const RESYNC_MESSAGES: u32 = 50;
const RESYNC_WAIT: Duration = Duration::from_secs(5);
const READ_BACK_TRIES: u32 = 10;
const READ_BACK_PAUSE: Duration = Duration::from_millis(10);
/// Under the desktop's three seconds before a stop escalates to a kill.
const STOP_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
enum AskKind {
    Permission,
    Form(Vec<Value>),
}

/// A request OpenCode waits on, and the session that owns it: a subagent's ask is answered
/// under the subagent's session.
#[derive(Clone)]
struct Ask {
    owner: String,
    kind: AskKind,
    shown: SessionEvent,
    answered: bool,
}

/// What the driver knows of its turn and of the run OpenCode has going.
#[derive(Default)]
struct Turn {
    /// The turn's first echo went out and its TurnDone has not.
    open: bool,
    /// A run read one of the open turn's messages.
    delivered: bool,
    /// A run this driver saw start has not ended.
    executing: bool,
    /// A stop was asked and no run's end, nor the stop finding none, has settled it yet.
    stopping: bool,
    /// Held messages being withdrawn; the turn's end waits for each to come back, so its
    /// hand-back reaches the relay ahead of the TurnDone it resends at.
    stop_cancels: HashSet<String>,
    /// That end's status, while it waits.
    done_owed: Option<String>,
    /// Messages steered again once after a run ended without reading them.
    woken: HashSet<String>,
    /// Messages whose prompt OpenCode has answered: one it has not is missing from its inbox
    /// too, which a read-back must not take for a withdrawal.
    admitted: HashSet<String>,
    /// A command's inbox id, which OpenCode names itself, by the driver's own.
    renamed: HashMap<String, String>,
    /// The messages a stop is withdrawing: those undelivered when it was pressed.
    stop_targets: HashSet<String>,
    /// The running run started with no turn open: a subagent's result woke the session.
    foreign: bool,
    /// Messages OpenCode holds undelivered, in send order; `Some` while the echo waits.
    undelivered: Vec<(String, Option<SessionEvent>)>,
    /// Commands posted whose inbox item OpenCode names itself.
    adopting: Vec<String>,
    /// Held messages the composer is taking back, and those OpenCode cancelled for it.
    withdrawing: HashSet<String>,
    withdrawn: HashSet<String>,
}

/// One POST, sent in order with every other.
enum Post {
    Prompt {
        id: String,
        body: Value,
    },
    /// `/compact`: a summary queued like a prompt, under the same id.
    Compact {
        id: String,
        body: Value,
    },
    Command {
        id: String,
        body: Value,
        fallback: Value,
    },
    Interrupt {
        session: String,
    },
    CancelInbox {
        id: String,
    },
    Wake {
        id: String,
    },
    Model {
        model: Value,
    },
    PermissionReply {
        owner: String,
        id: String,
        decision: &'static str,
    },
    FormReply {
        owner: String,
        id: String,
        answer: Value,
    },
    FormCancel {
        owner: String,
        id: String,
    },
}

struct Core {
    root: String,
    family: HashSet<String>,
    turn: Turn,
    asks: HashMap<String, Ask>,
    xlate: Translator,
    tx: broadcast::Sender<SessionEvent>,
    posts: mpsc::UnboundedSender<Post>,
    /// Unix ms at spawn: a read-back replays no stored message older.
    since: u64,
    // WHY: OpenCode stamps its events and stored messages in Unix ms, off this machine's clock.
    read_back_at: u64,
    settled_at: u64,
}

type Shared = Arc<StdMutex<Core>>;

fn lock(core: &Shared) -> MutexGuard<'_, Core> {
    core.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Core {
    fn emit(&self, event: SessionEvent) {
        let _ = self.tx.send(event);
    }

    fn post(&self, post: Post) {
        let _ = self.posts.send(post);
    }

    /// Mid-turn, a message from someone who hears back (`hold`) echoes once OpenCode reads it.
    fn send(&mut self, id: String, echo: SessionEvent, hold: bool) {
        if self.turn.open && hold {
            self.turn.undelivered.push((id, Some(echo)));
            return;
        }
        self.emit(echo);
        if !self.turn.open {
            // A stop pressed with no turn open is not this new turn's.
            self.turn.stopping = false;
            self.open_turn();
        }
        self.turn.undelivered.push((id, None));
    }

    fn open_turn(&mut self) {
        self.turn.open = true;
        self.turn.delivered = false;
    }

    /// OpenCode answered the prompt that sent it.
    fn admitted(&mut self, id: &str) {
        let id = self
            .turn
            .renamed
            .remove(id)
            .unwrap_or_else(|| id.to_string());
        if self.turn.undelivered.iter().any(|(sent, _)| *sent == id) {
            self.turn.admitted.insert(id);
        }
    }

    fn take_undelivered(&mut self, id: &str) -> Option<Option<SessionEvent>> {
        self.turn.admitted.remove(id);
        self.turn.stop_targets.remove(id);
        let at = self
            .turn
            .undelivered
            .iter()
            .position(|(sent, _)| sent == id)?;
        Some(self.turn.undelivered.remove(at).1)
    }

    fn echoed_undelivered(&self) -> bool {
        self.turn.undelivered.iter().any(|(_, held)| held.is_none())
    }

    fn enqueued(&mut self, ev: &OcEvent) {
        let id = ev.str("inboxID");
        let user = ev.data.pointer("/item/type").and_then(Value::as_str) == Some("user");
        let known = self.turn.undelivered.iter().any(|(sent, _)| sent == id);
        if user && !known && !self.turn.adopting.is_empty() {
            let ours = self.turn.adopting.remove(0);
            if let Some(entry) = self
                .turn
                .undelivered
                .iter_mut()
                .find(|(sent, _)| *sent == ours)
            {
                entry.0 = id.to_string();
            }
            self.turn.renamed.insert(ours, id.to_string());
        }
    }

    fn delivered(&mut self, id: &str) {
        let Some(held) = self.take_undelivered(id) else {
            return;
        };
        self.turn.withdrawing.remove(id);
        self.turn.stop_cancels.remove(id);
        if let Some(echo) = held {
            self.emit(echo);
        }
        if self.turn.done_owed.is_none() {
            if !self.turn.open {
                self.open_turn();
            }
            self.turn.delivered = true;
        }
        self.settle_owed();
    }

    fn cancelled(&mut self, id: &str) {
        if self.turn.withdrawing.remove(id) {
            self.take_undelivered(id);
            self.turn.withdrawn.insert(id.to_string());
            return;
        }
        self.turn.stop_cancels.remove(id);
        match self.take_undelivered(id) {
            Some(Some(echo)) => self.emit_all(declined_message(&echo)),
            // Nothing of the turn went to a run, and nothing of it is left to: it ends, a run going
            // or not.
            Some(None) if self.turn.open && !self.turn.delivered && !self.echoed_undelivered() => {
                let status = if self.turn.stopping {
                    "interrupted"
                } else {
                    "failed"
                };
                self.finish(status);
            }
            _ => {}
        }
        self.settle_owed();
    }

    /// A withdrawal OpenCode could not be asked for will not come back.
    fn cancel_failed(&mut self, id: &str) {
        self.turn.stop_cancels.remove(id);
        self.settle_owed();
    }

    fn withdrawals_pending(&self) -> bool {
        self.turn
            .undelivered
            .iter()
            .any(|(id, _)| self.turn.stop_cancels.contains(id))
    }

    fn settle_owed(&mut self) {
        if self.turn.done_owed.is_some()
            && !self.withdrawals_pending()
            && let Some(status) = self.turn.done_owed.take()
        {
            self.emit(self.xlate.ended_as(&status));
        }
    }

    fn emit_all(&self, events: impl IntoIterator<Item = SessionEvent>) {
        for event in events {
            self.emit(event);
        }
    }

    fn started(&mut self) {
        self.turn.executing = true;
        if !self.turn.open {
            self.turn.foreign = true;
        }
        // A stop asked as this run started, while an earlier one was ending.
        if self.turn.stopping {
            self.post(Post::Interrupt {
                session: self.root.clone(),
            });
        }
    }

    fn execution_end(&mut self, end: &str, outcome: Outcome, error: Option<&Value>) {
        self.turn.executing = false;
        self.decline_owned(&self.root.clone(), end);
        let ours = (self.turn.open && self.turn.delivered) || self.turn.stopping;
        if ours || (!self.turn.open && self.turn.foreign) {
            let status = if self.turn.stopping || outcome == Outcome::Interrupted {
                "interrupted"
            } else if outcome == Outcome::Failed {
                self.emit(failure_text(error));
                "failed"
            } else {
                "completed"
            };
            self.finish(status);
        }
        self.turn.foreign = false;
    }

    /// A run that never read them, or one that failed first, leaves them parked: steering them
    /// again starts a run, once. One a second run also left unread is withdrawn and handed
    /// back, so a run that keeps failing is not woken forever. Those a stop is withdrawing are
    /// left to it.
    fn wake_parked(&mut self) {
        let parked: Vec<(String, bool)> = self
            .turn
            .undelivered
            .iter()
            .filter(|(id, _)| {
                self.turn.admitted.contains(id) && !self.turn.stop_targets.contains(id)
            })
            .map(|(id, echo)| (id.clone(), echo.is_some()))
            .collect();
        for (id, held) in parked {
            if self.turn.woken.insert(id.clone()) {
                self.post(Post::Wake { id });
            } else {
                if held {
                    self.turn.stop_cancels.insert(id.clone());
                }
                self.post(Post::CancelInbox { id });
            }
        }
        // With no turn open, a hand-back still needs a TurnDone after it: the relay resends a
        // handed-back agent message at one.
        if !self.turn.open && self.turn.done_owed.is_none() && self.withdrawals_pending() {
            self.turn.done_owed = Some("failed".into());
        }
    }

    /// The turn's end; a stopped one waits for the stop's withdrawals of held messages.
    fn finish(&mut self, status: &str) {
        if self.withdrawals_pending() {
            self.turn.done_owed = Some(status.to_string());
        } else {
            self.emit(self.xlate.ended_as(status));
        }
        self.turn.open = false;
        self.turn.delivered = false;
        self.turn.stopping = false;
        // A run still going goes on outside a turn, and its end closes it.
        self.turn.foreign = self.turn.executing;
    }

    /// A stop found no run, and none was seen start: OpenCode starts a run as it admits a
    /// prompt, so nothing is left to end the turn.
    fn stop_missed(&mut self) {
        if self.turn.stopping && !self.turn.executing {
            self.finish("interrupted");
        }
    }

    /// Every held ask closes withdrawn; the stop, a stop for each subagent waiting on the user,
    /// and a withdrawal of each message OpenCode has not read go out behind what is queued.
    fn stop(&mut self) {
        let mut owners: Vec<String> = self.asks.values().map(|ask| ask.owner.clone()).collect();
        owners.sort();
        owners.dedup();
        let mut asks = self.open_asks();
        asks.sort();
        for id in asks {
            if let Some(ask) = self.answering(&id) {
                self.emit(withdrawal(&id, &ask));
            }
        }
        let undelivered: Vec<(String, bool)> = self
            .turn
            .undelivered
            .iter()
            .map(|(id, echo)| (id.clone(), echo.is_some()))
            .collect();
        if self.turn.open || self.turn.executing || !undelivered.is_empty() {
            self.turn.stopping = true;
        }
        // Each message OpenCode has not read is withdrawn first: a stop is not to run it later,
        // and a run a subagent's result wakes must find none of them parked.
        for (id, held) in undelivered {
            if held {
                self.turn.stop_cancels.insert(id.clone());
            }
            self.turn.stop_targets.insert(id.clone());
            self.post(Post::CancelInbox { id });
        }
        let root = self.root.clone();
        self.post(Post::Interrupt {
            session: root.clone(),
        });
        // A subagent waiting on the user stops with the turn, so no ask outlives the stop.
        for owner in owners.into_iter().filter(|owner| *owner != root) {
            self.post(Post::Interrupt { session: owner });
        }
    }

    fn post_failed(&mut self, id: &str, error: &str) {
        tracing::warn!("opencode prompt failed: {error}");
        match self.take_undelivered(id) {
            Some(Some(echo)) => self.emit_all(declined_message(&echo)),
            Some(None) => {
                self.emit(SessionEvent::AssistantText {
                    text: format!("⚠ OpenCode request failed: {error}"),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                });
                if self.turn.open && !self.turn.delivered && !self.echoed_undelivered() {
                    self.finish("failed");
                }
            }
            None => {}
        }
    }

    fn open_asks(&self) -> Vec<String> {
        self.asks
            .iter()
            .filter(|(_, ask)| !ask.answered)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn asked(&mut self, id: &str, owner: &str, kind: AskKind, shown: SessionEvent) {
        if id.is_empty() || self.asks.contains_key(id) {
            return;
        }
        self.emit(shown.clone());
        let ask = Ask {
            owner: owner.to_string(),
            kind,
            shown,
            answered: false,
        };
        self.asks.insert(id.to_string(), ask);
    }

    fn answering(&mut self, id: &str) -> Option<Ask> {
        let ask = self.asks.get_mut(id).filter(|ask| !ask.answered)?;
        ask.answered = true;
        Some(ask.clone())
    }

    fn answer(&mut self, id: &str, allow: bool, by: Option<ClientRef>) -> Option<Ask> {
        let ask = self.answering(id)?;
        self.emit(closing(id, &ask, allow, by));
        Some(ask)
    }

    // WHY: OpenCode still waits on an ask whose answer, or whose stop, never reached it.
    fn reopen_asks(&mut self, unanswered: impl Fn(&str, &Ask) -> bool) {
        let reopened: Vec<SessionEvent> = self
            .asks
            .iter_mut()
            .filter(|(id, ask)| ask.answered && unanswered(id, ask))
            .map(|(_, ask)| {
                ask.answered = false;
                ask.shown.clone()
            })
            .collect();
        self.emit_all(reopened);
    }

    fn close_ask(&mut self, id: &str, allow: bool) {
        self.answer(id, allow, None);
        self.asks.remove(id);
    }

    fn reply_permission(&mut self, owner: String, id: &str, allow: bool) {
        let decision = if allow { "once" } else { "reject" };
        self.post(Post::PermissionReply {
            owner,
            id: id.to_string(),
            decision,
        });
    }

    fn reply_form(&mut self, owner: String, id: &str, fields: &[Value], answers: &QuestionAnswers) {
        let id = id.to_string();
        if answers.is_empty() {
            self.post(Post::FormCancel { owner, id });
        } else {
            let answer = form_answer(fields, answers);
            self.post(Post::FormReply { owner, id, answer });
        }
    }

    /// An ended run drops its asks with no reply event.
    fn decline_owned(&mut self, owner: &str, end: &str) {
        let mut gone: Vec<String> = self
            .asks
            .iter()
            .filter(|(id, ask)| ask.owner == owner && !made_before(end, id))
            .map(|(id, _)| id.clone())
            .collect();
        gone.sort();
        for id in gone {
            self.close_ask(&id, false);
        }
    }

    fn take(&mut self, ev: &OcEvent, asks_listed_since: bool) {
        let from = ev.session().unwrap_or_default().to_string();
        if ev.kind == "session.created" {
            let parent = ev.str("parentID");
            if !parent.is_empty() && self.family.contains(parent) {
                self.family.insert(from.clone());
            }
        }
        if !self.family.contains(&from) {
            return;
        }
        let outcome = Outcome::of(&ev.kind);
        let made_at = ev.created.unwrap_or(u64::MAX);
        let read_back = made_at <= self.read_back_at;
        let is_ask = matches!(ev.kind.as_str(), "permission.asked" | "form.created");
        let run_over = from == self.root && read_back && made_at < self.settled_at;
        if is_ask && (asks_listed_since || run_over) {
            return;
        }
        match ev.kind.as_str() {
            "permission.asked" => {
                let ask = permission_ask(&ev.data);
                self.asked(ev.str("id"), &from, AskKind::Permission, ask);
                return;
            }
            "permission.replied" => {
                self.close_ask(ev.str("requestID"), ev.str("reply") != "reject");
                return;
            }
            "form.created" => {
                let form = ev.data.get("form").unwrap_or(&Value::Null);
                let id = form.get("id").and_then(Value::as_str).unwrap_or_default();
                let kind = AskKind::Form(form_fields(form));
                self.asked(id, &from, kind, form_ask(form));
                return;
            }
            "form.replied" | "form.cancelled" => {
                self.close_ask(ev.str("id"), true);
                return;
            }
            _ => {}
        }
        if from != self.root {
            let content = self.xlate.child(&from, ev);
            self.emit_all(content);
            if outcome.is_some() {
                self.decline_owned(&from, &ev.id);
            }
            return;
        }
        match ev.kind.as_str() {
            "session.inbox.enqueued" => self.enqueued(ev),
            "session.inbox.delivered" => self.delivered(ev.str("inboxID")),
            "session.inbox.cancelled" => self.cancelled(ev.str("inboxID")),
            "session.execution.started" if !read_back => self.started(),
            // WHY: a read-back that found no message of a run yet still covers its start.
            "session.step.started" if !read_back && !self.turn.executing => self.started(),
            _ => {}
        }
        let content = self.xlate.content(ev);
        self.emit_all(content);
        if let Some(outcome) = outcome.filter(|_| !read_back || made_at > self.settled_at) {
            self.settled_at = self.settled_at.max(ev.created.unwrap_or_default());
            self.wake_parked();
            self.execution_end(&ev.id, outcome, ev.data.get("error"));
        }
    }

    // WHY: once the clock is set back, a new event looks like one the read-back covered.
    fn clock_reads(&mut self, now: u64) {
        if now < self.read_back_at {
            self.read_back_at = 0;
        }
    }

    /// What OpenCode holds after a gap in the stream, folded in as the events it stands for.
    fn resync(&mut self, seen: ReadBack) {
        let ReadBack {
            at,
            left_inbox,
            busy,
            messages,
            asks,
        } = seen;
        self.read_back_at = at;
        let settled_before = self.settled_at;
        let mut run_over = false;
        for message in messages.iter().rev() {
            let id = stored_id(message);
            let at = stored_at(message).unwrap_or_default();
            self.delivered(id);
            match stored_type(message) {
                "assistant" if at >= self.since => {
                    let replayed = self.xlate.replay(message);
                    self.turn.foreign |=
                        !self.turn.open && at > settled_before && !replayed.is_empty();
                    self.emit_all(replayed);
                }
                "idle" if at > settled_before => {
                    let outcome = Outcome::of_idle(message);
                    self.execution_end(id, outcome, message.get("error"));
                    run_over = true;
                }
                _ => {}
            }
        }
        let newest = newest_of_a_run(&messages);
        let settled = if busy {
            newest.and_then(stored_at)
        } else {
            Some(at)
        };
        self.settled_at = settled_before.max(settled.unwrap_or_default());
        for id in left_inbox {
            self.cancelled(&id);
        }
        let running = busy && newest.is_some_and(|m| stored_type(m) != "idle");
        // WHY: OpenCode up to 2.4.2 stores no `idle` for a run a refused ask ended.
        let unstored_end = !busy
            && (self.turn.executing
                || self.turn.foreign
                || (self.turn.open && self.turn.delivered));
        if run_over || unstored_end {
            self.wake_parked();
        }
        if unstored_end {
            self.execution_end("", Outcome::Interrupted, None);
        }
        self.turn.executing = running;
        self.turn.foreign |= running && !self.turn.open;
        if let Some(reply) = messages.iter().find(|m| stored_type(m) == "assistant") {
            let mode = self.xlate.stored_agent(reply);
            self.emit_all(mode);
        }
        let Some(asks) = asks else {
            return;
        };
        let gone: Vec<String> = self
            .asks
            .keys()
            .filter(|id| !asks.iter().any(|(listed, _, _)| listed == *id))
            .cloned()
            .collect();
        for id in gone {
            self.close_ask(&id, false);
        }
        for (id, owner, ask) in asks {
            match ask {
                Listed::Permission(data) => {
                    let ask = permission_ask(&data);
                    self.asked(&id, &owner, AskKind::Permission, ask);
                }
                Listed::Form(form) => {
                    let kind = AskKind::Form(form_fields(&form));
                    self.asked(&id, &owner, kind, form_ask(&form));
                }
            }
        }
    }
}

fn newest_of_a_run(messages: &[Value]) -> Option<&Value> {
    messages.iter().find(|message| {
        matches!(
            stored_type(message),
            "user" | "synthetic" | "compaction" | "assistant" | "idle"
        )
    })
}

// WHY: OpenCode makes every id, whatever its prefix, from one clock and counter, so they sort by age.
fn made_before(id: &str, other: &str) -> bool {
    let (Some((_, id)), Some((_, other))) = (id.split_once('_'), other.split_once('_')) else {
        return false;
    };
    id < other
}

fn stored_at(message: &Value) -> Option<u64> {
    message.pointer("/time/created").and_then(Value::as_u64)
}

fn stored_id(message: &Value) -> &str {
    message
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn stored_type(message: &Value) -> &str {
    message
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

enum Listed {
    Permission(Value),
    Form(Value),
}

struct ReadBack {
    at: u64,
    left_inbox: Vec<String>,
    busy: bool,
    /// Newest first.
    messages: Vec<Value>,
    asks: Option<Vec<(String, String, Listed)>>,
}

/// The row that closes an ask; a form's carries no decision.
fn closing(id: &str, ask: &Ask, allow: bool, by: Option<ClientRef>) -> SessionEvent {
    match ask.kind {
        AskKind::Permission => SessionEvent::PermissionResolved {
            request_id: id.to_string(),
            allow,
            withdrawn: false,
            by,
        },
        AskKind::Form(_) => SessionEvent::QuestionAnswered {
            request_id: id.to_string(),
            withdrawn: false,
            by,
        },
    }
}

/// The row that closes an ask a stop drops: no one answered it.
fn withdrawal(id: &str, ask: &Ask) -> SessionEvent {
    let request_id = id.to_string();
    match ask.kind {
        AskKind::Permission => SessionEvent::PermissionResolved {
            request_id,
            allow: false,
            withdrawn: true,
            by: None,
        },
        AskKind::Form(_) => SessionEvent::QuestionAnswered {
            request_id,
            withdrawn: true,
            by: None,
        },
    }
}

/// An id in OpenCode's ascending format: the low 48 bits of `ms * 0x1000 + counter`.
fn message_id() -> String {
    static LAST: StdMutex<u64> = StdMutex::new(0);
    let now = now_ms().wrapping_mul(0x1000);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    *last = now.max(*last + 1);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("msg_{:012x}{}", *last & 0xffff_ffff_ffff, &suffix[..14])
}

pub(crate) fn model_ref(model: &(String, String)) -> Value {
    json!({ "id": model.1, "providerID": model.0 })
}

fn parse_model(id: &str) -> Option<(String, String)> {
    id.split_once('/')
        .map(|(p, m)| (p.to_string(), m.to_string()))
        .filter(|(p, m)| !p.is_empty() && !m.is_empty())
}

pub struct OpenCodeDriver {
    server: Arc<OpenCodeServer>,
    session_id: String,
    skills: HashSet<String>,
    /// What OpenCode can run as `/name`: its commands, and its skills.
    commands: HashSet<String>,
    invocable_skills: HashSet<String>,
    model: StdMutex<Option<(String, String)>>,
    events: broadcast::Sender<SessionEvent>,
    kill_flag: Arc<KillFlag>,
    filter_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    core: Shared,
}

impl OpenCodeDriver {
    pub async fn spawn(
        server: Arc<OpenCodeServer>,
        cwd: &str,
        model: Option<String>,
        resume: Option<&str>,
    ) -> Result<(Arc<Self>, broadcast::Receiver<SessionEvent>), String> {
        let model = model.as_deref().and_then(parse_model);
        let (session_id, lost) = match resume {
            Some(id) => match server.missing_session(id).await? {
                None => (id.to_string(), None),
                Some(status) => (
                    server.create_session(cwd, model.as_ref()).await?,
                    Some((id, status)),
                ),
            },
            None => (server.create_session(cwd, model.as_ref()).await?, None),
        };
        let resumed = lost.is_none() && resume.is_some();

        // OpenCode's prompt route does not parse slash commands: a typed `/name` runs through
        // its command route, or as a prompt carrying the skill. The local skill index only
        // decides which invocations carry the cross-harness routing preamble.
        let skill_scan = tokio::task::spawn_blocking({
            let cwd = cwd.to_string();
            let home = server.home().to_path_buf();
            move || {
                crate::skills::list_skills(
                    Some(std::path::Path::new(&cwd)),
                    &crate::skills::SkillHome::under(&home),
                )
                .into_iter()
                .map(|skill| skill.name)
                .collect::<HashSet<String>>()
            }
        });
        let (skills, commands, invocable_skills) = tokio::join!(
            skill_scan,
            server.names("/command", "name", cwd),
            server.names("/skill", "id", cwd),
        );
        let skills = skills.unwrap_or_default();
        let discovered = |found: Result<HashSet<String>, String>, what: &str| {
            found.unwrap_or_else(|error| {
                tracing::warn!("opencode {what} discovery failed; `/name` falls back to a plain prompt: {error}");
                HashSet::new()
            })
        };
        let commands = discovered(commands, "command");
        let invocable_skills = discovered(invocable_skills, "skill");

        let (events, _) = broadcast::channel(EVENT_CAP);
        let primary_rx = events.subscribe();
        let _ = events.send(SessionEvent::Init {
            provider_session_id: session_id.clone(),
            model: model.as_ref().map(|(p, m)| format!("{p}/{m}")),
            mcp_servers: None,
        });
        if let Some((lost, status)) = lost {
            tracing::warn!(
                "opencode no longer has session {lost} ({status}); continuing in {session_id} without its earlier turns"
            );
            let _ = events.send(SessionEvent::ProtocolError {
                detail: "OpenCode no longer has this conversation; it continues without the earlier turns".into(),
                raw: format!("OpenCode answered {status} for session {lost}; started {session_id}"),
            });
        }
        if let Some(tokens) = model.as_ref().and_then(|(p, m)| {
            let id = format!("{p}/{m}");
            crate::opencode::config::opencode_model_context_window(&id)
                .or_else(|| server.model_context(&id))
        }) {
            let _ = events.send(SessionEvent::ContextWindow { tokens });
        }

        let (posts, queued) = mpsc::unbounded_channel();
        let spawned = now_ms();
        let core = Arc::new(StdMutex::new(Core {
            root: session_id.clone(),
            family: HashSet::from([session_id.clone()]),
            turn: Turn::default(),
            asks: HashMap::new(),
            xlate: Translator::default(),
            tx: events.clone(),
            posts,
            since: spawned,
            read_back_at: 0,
            settled_at: spawned,
        }));
        if let (true, Some(model)) = (resumed, &model) {
            lock(&core).post(Post::Model {
                model: model_ref(model),
            });
        }
        spawn_posts(&server, &session_id, &core, queued);

        let task = spawn_filter(&server, core.clone(), events.clone());
        let driver = Arc::new(Self {
            server,
            session_id,
            skills,
            commands,
            invocable_skills,
            model: StdMutex::new(model),
            events,
            kill_flag: Arc::new(KillFlag::default()),
            filter_task: Mutex::new(Some(task)),
            core,
        });
        Ok((driver, primary_rx))
    }

    /// Stops the run and withdraws the messages it has not read before a relaunch reuses the
    /// session; the next driver on it waits for this.
    fn end(&self, outcome: ExitOutcome) {
        let held: Vec<String> = {
            let core = lock(&self.core);
            core.turn
                .undelivered
                .iter()
                .map(|(id, _)| id.clone())
                .collect()
        };
        let session = self.session_id.clone();
        let server = self.server.clone();
        let (done, stopped) = watch::channel(false);
        self.server.stopping(&session, stopped);
        self.server.spawn(async move {
            for id in held {
                let path = format!("/session/{session}/inbox/{id}");
                let _ = server
                    .request(reqwest::Method::DELETE, &path)
                    .timeout(STOP_WAIT)
                    .send()
                    .await;
            }
            let interrupt = server
                .request(
                    reqwest::Method::POST,
                    &format!("/session/{session}/interrupt"),
                )
                .query(&[("resume", "false")]);
            if let Err(e) = interrupt.timeout(STOP_WAIT).send().await {
                tracing::warn!("opencode interrupt of {session} failed: {e}");
            }
            let _ = done.send(true);
        });
        if let Ok(mut guard) = self.filter_task.try_lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
        let _ = self.events.send(SessionEvent::Exited {
            outcome,
            code: None,
            stderr_tail: String::new(),
        });
    }

    pub async fn delete_session(&self) {
        let path = format!("/session/{}", self.session_id);
        if let Err(e) = self
            .server
            .request(reqwest::Method::DELETE, &path)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
        {
            tracing::warn!("opencode session delete failed: {e}");
        }
    }

    fn invocation_body(&self, id: &str, text: &str, prompt_name: Option<&str>) -> Post {
        let model = self.model.lock().ok().and_then(|model| model.clone());
        let prompt = json!({ "id": id, "text": text, "delivery": "steer" });
        if prompt_name.is_none()
            && slash::protocol(Harness::Opencode, text).map(|(call, _)| call)
                == Some(Protocol::Compact)
        {
            return Post::Compact {
                id: id.to_string(),
                body: json!({ "id": id, "delivery": "steer" }),
            };
        }
        let Some(invocation) = leading_invocation(text, prompt_name) else {
            return Post::Prompt {
                id: id.to_string(),
                body: prompt,
            };
        };
        let arguments = if self.skills.contains(invocation.name) {
            routed_skill_arguments(skill_base_for_model(model.as_ref()), invocation.arguments)
        } else {
            invocation.arguments.to_string()
        };
        if self.invocable_skills.contains(invocation.name) {
            let body = json!({
                "id": id, "text": arguments, "delivery": "steer",
                "skills": [{ "id": invocation.name }],
            });
            return Post::Prompt {
                id: id.to_string(),
                body,
            };
        }
        if self.commands.contains(invocation.name) {
            let body = json!({ "name": invocation.name, "text": arguments, "delivery": "steer" });
            return Post::Command {
                id: id.to_string(),
                body,
                fallback: prompt,
            };
        }
        Post::Prompt {
            id: id.to_string(),
            body: prompt,
        }
    }
}

/// Every POST in the order the driver made it, each once the one before is answered. The first
/// waits for a stop an earlier driver of this session still has in flight.
fn spawn_posts(
    server: &Arc<OpenCodeServer>,
    session: &str,
    core: &Shared,
    mut queued: mpsc::UnboundedReceiver<Post>,
) {
    let server = server.clone();
    let session = session.to_string();
    let tasks = server.clone();
    // Weak: the core holds this queue's sender, so a strong hold would keep both, and the
    // server, alive after the driver is gone.
    let core = Arc::downgrade(core);
    tasks.spawn(async move {
        if let Some(mut stopped) = server.stop_in_flight(&session) {
            let _ = tokio::time::timeout(STOP_WAIT * 2, stopped.wait_for(|done| *done)).await;
        }
        while let Some(post) = queued.recv().await {
            send_post(&server, &session, &core, post).await;
        }
    });
}

async fn send_post(
    server: &OpenCodeServer,
    session: &str,
    core: &Weak<StdMutex<Core>>,
    post: Post,
) {
    let with_core = |change: &dyn Fn(&mut Core)| {
        if let Some(core) = core.upgrade() {
            change(&mut lock(&core));
        }
    };
    let post_json =
        |path: String, body: Value| server.request(reqwest::Method::POST, &path).json(&body);
    let sent = async |request: reqwest::RequestBuilder| {
        request
            .timeout(RESYNC_WAIT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
    };
    let answer_failed = |id: &str, e: &reqwest::Error| {
        if e.status() != Some(reqwest::StatusCode::NOT_FOUND) {
            with_core(&|c| c.reopen_asks(|ask, _| ask == id));
        }
    };
    let is_compact = matches!(post, Post::Compact { .. });
    match post {
        Post::Prompt { id, body } | Post::Compact { id, body } => {
            let route = if is_compact { "compact" } else { "prompt" };
            match sent(post_json(format!("/session/{session}/{route}"), body)).await {
                Ok(_) => with_core(&|c| c.admitted(&id)),
                Err(e) => with_core(&|c| c.post_failed(&id, &e.to_string())),
            }
        }
        Post::Command { id, body, fallback } => {
            with_core(&|c| c.turn.adopting.push(id.clone()));
            let ran = sent(post_json(format!("/session/{session}/command"), body)).await;
            if ran.is_ok() {
                with_core(&|c| c.admitted(&id));
            }
            if let Err(e) = ran {
                tracing::warn!("opencode command failed; sending it as a plain prompt: {e}");
                with_core(&|c| c.turn.adopting.retain(|adopting| *adopting != id));
                match sent(post_json(format!("/session/{session}/prompt"), fallback)).await {
                    Ok(_) => with_core(&|c| c.admitted(&id)),
                    Err(e) => with_core(&|c| c.post_failed(&id, &e.to_string())),
                }
            }
        }
        Post::Interrupt { session: target } => {
            let request = server
                .request(
                    reqwest::Method::POST,
                    &format!("/session/{target}/interrupt"),
                )
                .query(&[("resume", "false")]);
            match sent(request).await {
                Ok(resp) => {
                    let body: Value = resp.json().await.unwrap_or(Value::Null);
                    let interrupted = body
                        .get("interrupted")
                        .or_else(|| body.pointer("/data/interrupted"))
                        .and_then(Value::as_bool);
                    if target == session && interrupted == Some(false) {
                        with_core(&|c| c.stop_missed());
                    }
                }
                Err(e) => {
                    tracing::warn!("opencode interrupt of {target} failed: {e}");
                    with_core(&|c| c.reopen_asks(|_, ask| ask.owner == target));
                }
            }
        }
        Post::CancelInbox { id } => {
            let path = format!("/session/{session}/inbox/{id}");
            if let Err(e) = sent(server.request(reqwest::Method::DELETE, &path)).await {
                tracing::warn!("opencode inbox cancel of {id} failed: {e}");
                with_core(&|c| c.cancel_failed(&id));
            }
        }
        Post::Wake { id } => {
            let path = format!("/session/{session}/inbox/{id}");
            let wake = server
                .request(reqwest::Method::PATCH, &path)
                .json(&json!({ "delivery": "steer" }));
            if let Err(e) = sent(wake).await {
                tracing::warn!("opencode inbox wake of {id} failed: {e}");
            }
        }
        Post::Model { model } => {
            let body = json!({ "model": model });
            if let Err(e) = sent(post_json(format!("/session/{session}/model"), body)).await {
                tracing::warn!("opencode model switch failed: {e}");
            }
        }
        Post::PermissionReply {
            owner,
            id,
            decision,
        } => {
            let path = format!("/session/{owner}/permission/{id}/reply");
            if let Err(e) = sent(post_json(path, json!({ "decision": decision }))).await {
                tracing::warn!("opencode permission reply {id} failed: {e}");
                answer_failed(&id, &e);
            }
        }
        Post::FormReply { owner, id, answer } => {
            let path = format!("/session/{owner}/form/{id}/reply");
            if let Err(e) = sent(post_json(path, json!({ "answer": answer }))).await {
                tracing::warn!("opencode form reply {id} failed: {e}");
                answer_failed(&id, &e);
            }
        }
        Post::FormCancel { owner, id } => {
            let path = format!("/session/{owner}/form/{id}");
            if let Err(e) = sent(server.request(reqwest::Method::DELETE, &path)).await {
                tracing::warn!("opencode form cancel {id} failed: {e}");
                answer_failed(&id, &e);
            }
        }
    }
}

/// Reads the server's event stream for this session until the driver ends or the server exits.
fn spawn_filter(
    server: &Arc<OpenCodeServer>,
    core: Shared,
    events: broadcast::Sender<SessionEvent>,
) -> tokio::task::JoinHandle<()> {
    let mut sse = server.subscribe();
    let mut exit = server.exit_watch();
    let reader = server.clone();
    let translate = async move {
        let mut older: usize = 0;
        loop {
            match sse.recv().await {
                Ok(ev) if ev.kind != "server.connected" => {
                    let mut core = lock(&core);
                    core.clock_reads(now_ms());
                    core.take(&ev, older > 0);
                    older = older.saturating_sub(1);
                }
                // OpenCode starts every event stream with it, so one here follows a gap.
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    let queued = sse.len();
                    let (root, family, admitted) = {
                        let core = lock(&core);
                        (
                            core.root.clone(),
                            core.family.clone(),
                            core.turn.admitted.clone(),
                        )
                    };
                    older = queued;
                    match read_back(&reader, &root, &family, &admitted).await {
                        Some(seen) => lock(&core).resync(seen),
                        None => {
                            tracing::warn!("opencode session {root} could not be read back");
                            older = 0;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    let exited = async move {
        let exited = exit.wait_for(Option::is_some).await.ok()?;
        exited.clone()
    };
    server.spawn(async move {
        tokio::select! {
            biased;
            () = translate => {}
            Some(exited) = exited => {
                let _ = events.send(exited);
            }
        }
    })
}

// WHY: OpenCode offers no snapshot, but what two reads in a row agree on held at the moment between them.
async fn read_back(
    server: &OpenCodeServer,
    root: &str,
    family: &HashSet<String>,
    admitted: &HashSet<String>,
) -> Option<ReadBack> {
    let deadline = tokio::time::Instant::now() + RESYNC_WAIT;
    let mut last: Option<(u64, Held)> = None;
    let mut agreed = false;
    for attempt in 0..READ_BACK_TRIES {
        tokio::time::sleep(READ_BACK_PAUSE * attempt).await;
        // WHY: an event made in this same millisecond may miss the read.
        let at = now_ms().saturating_sub(1);
        let read = tokio::time::timeout_at(deadline, Held::read(server, root)).await;
        let Ok(Some(held)) = read else {
            continue;
        };
        agreed = last
            .as_ref()
            .is_some_and(|(_, before)| before.shape() == held.shape());
        last = Some((at, held));
        if agreed {
            break;
        }
    }
    let (at, held) = last?;
    let asks = list_asks(server, family).await;
    Some(held.into_read_back(at, agreed, admitted, asks))
}

struct Held {
    inbox: Vec<Value>,
    busy: bool,
    messages: Vec<Value>,
}

impl Held {
    async fn read(server: &OpenCodeServer, root: &str) -> Option<Self> {
        let messages = format!("/session/{root}/message?limit={RESYNC_MESSAGES}&order=desc");
        Some(Self {
            inbox: list(server, &format!("/session/{root}/inbox")).await?,
            busy: {
                let active: Value = get(server, "/session/active").await?.json().await.ok()?;
                active.get("data")?.get(root).is_some()
            },
            messages: list(server, &messages).await?,
        })
    }

    // WHY: a message's text may grow between two reads; its events add only what isn't shown.
    fn shape(&self) -> (Vec<&str>, bool, Vec<&str>) {
        (
            self.inbox.iter().map(stored_id).collect(),
            self.busy,
            self.messages.iter().map(stored_id).collect(),
        )
    }

    fn into_read_back(
        self,
        at: u64,
        agreed: bool,
        admitted: &HashSet<String>,
        asks: Option<Vec<(String, String, Listed)>>,
    ) -> ReadBack {
        let kept: HashSet<&str> = self
            .inbox
            .iter()
            .chain(&self.messages)
            .map(stored_id)
            .collect();
        let left_inbox = admitted
            .iter()
            .filter(|id| !kept.contains(id.as_str()))
            .cloned()
            .collect();
        // WHY: a lone read lists its messages last, so one made since shows a run its `active` may miss.
        let newest = newest_of_a_run(&self.messages)
            .and_then(stored_at)
            .filter(|made_at| !agreed && *made_at > at);
        ReadBack {
            at: newest.unwrap_or(at),
            left_inbox,
            busy: self.busy || newest.is_some(),
            messages: self.messages,
            asks,
        }
    }
}

async fn get(server: &OpenCodeServer, path: &str) -> Option<reqwest::Response> {
    server
        .request(reqwest::Method::GET, path)
        .timeout(RESYNC_WAIT)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()
}

async fn list(server: &OpenCodeServer, path: &str) -> Option<Vec<Value>> {
    let listed: Value = get(server, path).await?.json().await.ok()?;
    listed.get("data")?.as_array().cloned()
}

async fn list_asks(
    server: &OpenCodeServer,
    family: &HashSet<String>,
) -> Option<Vec<(String, String, Listed)>> {
    let mut asks = Vec::new();
    for member in family {
        let (permissions, forms) = (
            format!("/session/{member}/permission"),
            format!("/session/{member}/form"),
        );
        let (permissions, forms) = tokio::join!(list(server, &permissions), list(server, &forms));
        let listed = |ask: Value, kind: fn(Value) -> Listed| {
            (stored_id(&ask).to_string(), member.clone(), kind(ask))
        };
        asks.extend(
            permissions?
                .into_iter()
                .map(|p| listed(p, Listed::Permission)),
        );
        asks.extend(forms?.into_iter().map(|f| listed(f, Listed::Form)));
    }
    Some(asks)
}

impl AgentDriver for OpenCodeDriver {
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.events.subscribe()
    }

    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> CoreResult<()> {
        let echo = SessionEvent::UserMessage {
            text: text.to_string(),
            stage: stage.map(str::to_string),
            prompt_name: prompt_name.map(str::to_string),
            client_message_id: client_message_id.map(str::to_string),
            author: None,
            attachments: Vec::new(),
        };
        let id = message_id();
        let post = self.invocation_body(&id, text, prompt_name);
        let mut core = lock(&self.core);
        core.send(id, echo, client_message_id.is_some());
        core.post(post);
        Ok(())
    }

    fn cancel_queued_message<'a>(
        &'a self,
        client_message_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = CoreResult<bool>> + Send + 'a>> {
        Box::pin(async move {
            let held = {
                let core = lock(&self.core);
                core.turn
                    .undelivered
                    .iter()
                    .find_map(|(id, echo)| match echo {
                        Some(SessionEvent::UserMessage {
                            client_message_id: Some(cmid),
                            ..
                        }) if cmid == client_message_id => Some(id.clone()),
                        _ => None,
                    })
            };
            let Some(id) = held else {
                return Ok(false);
            };
            lock(&self.core).turn.withdrawing.insert(id.clone());
            let path = format!("/session/{}/inbox/{id}", self.session_id);
            let deleted = self
                .server
                .request(reqwest::Method::DELETE, &path)
                .timeout(RESYNC_WAIT)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            // OpenCode answers the delete of a message it already read as a no-op, so only its
            // `inbox.cancelled` says the withdrawal won.
            let deadline = tokio::time::Instant::now() + STOP_WAIT;
            while deleted.is_ok() && tokio::time::Instant::now() < deadline {
                if !lock(&self.core)
                    .turn
                    .undelivered
                    .iter()
                    .any(|(sent, _)| *sent == id)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let mut core = lock(&self.core);
            core.turn.withdrawing.remove(&id);
            Ok(core.turn.withdrawn.remove(&id))
        })
    }

    fn set_model(&self, model: Option<String>) {
        let parsed = model.as_deref().and_then(parse_model);
        if let Ok(mut m) = self.model.lock() {
            *m = parsed.clone();
        }
        if let Some(model) = parsed {
            lock(&self.core).post(Post::Model {
                model: model_ref(&model),
            });
        }
    }

    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        _message: Option<&str>,
    ) -> CoreResult<()> {
        let mut core = lock(&self.core);
        let owner = match core.answer(request_id, allow, None) {
            Some(ask) => ask.owner,
            None => core.root.clone(),
        };
        core.reply_permission(owner, request_id, allow);
        Ok(())
    }

    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> CoreResult<()> {
        let mut core = lock(&self.core);
        let (owner, fields) = match core.answer(request_id, true, None) {
            Some(Ask {
                owner,
                kind: AskKind::Form(fields),
                ..
            }) => (owner, fields),
            Some(Ask { owner, .. }) => (owner, Vec::new()),
            None => (core.root.clone(), Vec::new()),
        };
        core.reply_form(owner, request_id, &fields, &answers);
        Ok(())
    }

    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> CoreResult<AskTaken> {
        let mut core = lock(&self.core);
        let open = core.asks.get(request_id).filter(|ask| !ask.answered);
        let form = match open.map(|ask| &ask.kind) {
            None => return Ok(AskTaken::NotPending),
            Some(kind) => matches!(kind, AskKind::Form(_)),
        };
        if form != reply.answers_question() {
            return Ok(AskTaken::OtherKind);
        }
        let allow = match &reply {
            AskReply::Permission { allow, .. } => *allow,
            AskReply::Answers(_) => true,
        };
        let Some(Ask { owner, kind, .. }) = core.answer(request_id, allow, Some(by)) else {
            return Ok(AskTaken::NotPending);
        };
        match (reply, kind) {
            (AskReply::Answers(answers), AskKind::Form(fields)) => {
                core.reply_form(owner, request_id, &fields, &answers)
            }
            _ => core.reply_permission(owner, request_id, allow),
        }
        Ok(AskTaken::Answered)
    }

    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(lock(&self.core).open_asks())
    }

    fn interrupt(&self) -> CoreResult<()> {
        lock(&self.core).stop();
        Ok(())
    }

    fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar {
            cost_usd: Some(lock(&self.core).xlate.cost_total),
            thread_tokens: None,
        }
    }

    fn kill(&self) {
        if self.kill_flag.mark_killed() {
            self.end(ExitOutcome::Killed);
        }
    }

    fn kill_detached(&self) {
        if self.kill_flag.mark_detached() {
            self.end(ExitOutcome::Detached);
        }
    }

    fn pid(&self) -> Option<u32> {
        None
    }

    fn provider_settings_outdated(&self) -> bool {
        self.server.retired()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillBase {
    Claude,
    Codex,
}

fn skill_base_for_model(model: Option<&(String, String)>) -> SkillBase {
    let Some((provider, model)) = model else {
        return SkillBase::Codex;
    };
    let id = format!("{provider}/{model}").to_ascii_lowercase();
    if provider.eq_ignore_ascii_case("anthropic") || id.contains("claude") {
        SkillBase::Claude
    } else {
        SkillBase::Codex
    }
}

struct Invocation<'a> {
    name: &'a str,
    arguments: &'a str,
}

fn leading_invocation<'a>(text: &'a str, prompt_name: Option<&str>) -> Option<Invocation<'a>> {
    // Custom prompts have already been expanded by the app. Their bodies are
    // ordinary user text even if the first line happens to resemble a skill.
    if prompt_name.is_some() {
        return None;
    }
    let text = text.trim_start();
    let rest = text.strip_prefix('/').or_else(|| text.strip_prefix('$'))?;
    let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty() {
        return None;
    }
    Some(Invocation {
        name,
        arguments: rest[name_end..].trim_start(),
    })
}

fn routed_skill_arguments(base: SkillBase, arguments: &str) -> String {
    let (platform, agent_source) = match base {
        SkillBase::Claude => ("Claude", "the matching .claude/agents/<name>.md persona"),
        SkillBase::Codex => (
            "Codex",
            "the matching .codex/agents/<name>.toml persona, or ~/.claude/agents/<name>.md when no TOML exists",
        ),
    };
    let routing = format!(
        "<hyprlayer-skill-routing>\n\
         Base platform: {platform}. Where this skill distinguishes harness behavior, follow its \
         {platform} path. OpenCode is only the execution harness: if it cannot load a named \
         {platform} agent directly, read {agent_source} and carry those instructions into a \
         generic subagent.\n\
         </hyprlayer-skill-routing>"
    );
    if arguments.is_empty() {
        routing
    } else {
        format!("{routing}\n\n{arguments}")
    }
}
