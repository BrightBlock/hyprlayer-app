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
use tokio::sync::{Mutex, Notify, broadcast, mpsc, watch};

use crate::agent::{
    AgentDriver, AskReply, AskTaken, KillFlag, Message, OwedCut, UsageSoFar, declined_message,
    echoed_id,
};
use crate::claude::{ExitOutcome, SessionEvent};
use crate::error::Result as CoreResult;
use crate::models::Harness;
use crate::models::session::{ClientRef, QuestionAnswers};
use crate::opencode::runtime::{OpenCodeServer, OpenCodeSessionOpts};
use crate::opencode::translate::{
    OcEvent, Outcome, Translator, failure_text, form_answer, form_ask, form_fields, permission_ask,
};
use crate::slash::{self, Protocol};

const EVENT_CAP: usize = 1024;
const RESYNC_MESSAGES: usize = 50;
const REVERT_PAGE: usize = 100;
const RESYNC_WAIT: Duration = Duration::from_secs(5);
// WHY: events wait behind a read-back, so a late answer costs a delay, and giving up costs what the gap held.
const READ_BACK_WAIT: Duration = Duration::from_secs(30);
const RESYNC_TRIES: u32 = 10;
const RESYNC_PAUSE: Duration = Duration::from_millis(10);
// WHY: read after the greatest sequence, the log route answers only where the log stands.
const LOG_END: u64 = (1 << 53) - 1;
/// Under the desktop's three seconds before a stop escalates to a kill.
const STOP_WAIT: Duration = Duration::from_secs(2);
const STOPPED: &str = "<system-reminder>\nThe user stopped you before you had finished. Until they \
    write again, do not start or go on with the stopped work: a background command that ends, or a \
    message that begins `[from hyprlayer`, is not the user writing. Say what it reports, and offer \
    to go on with the stopped work, once.\n\
    </system-reminder>";

enum AskKind {
    Permission,
    Form(Vec<Value>),
}

/// A request OpenCode waits on, and the session that owns it: a subagent's ask is answered
/// under the subagent's session.
struct Ask {
    owner: String,
    kind: AskKind,
    listed: bool,
}

struct Undelivered {
    id: String,
    inbox_id: Option<String>,
    echo: Option<SessionEvent>,
    person: bool,
    post: Post,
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
    /// The messages a stop is withdrawing: those undelivered when it was pressed.
    stop_targets: HashSet<String>,
    shown_since_end: bool,
    step: Option<String>,
    undelivered: Vec<Undelivered>,
    /// Commands posted whose inbox item OpenCode names itself.
    adopting: Vec<String>,
    /// Held messages the composer is taking back, and those OpenCode cancelled for it.
    withdrawing: HashSet<String>,
    withdrawn: HashSet<String>,
    wake_held: bool,
    recalled: HashSet<String>,
    returned: HashSet<String>,
    shells: HashMap<String, bool>,
}

type ModeReply =
    Arc<StdMutex<Option<tokio::sync::oneshot::Sender<std::result::Result<(), String>>>>>;

#[derive(Clone)]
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
    StayStopped,
    Note(NoteFor),
    Background,
    Cut,
    CancelInbox {
        id: String,
    },
    Wake,
    Model {
        model: Value,
    },
    Permissions {
        mode: crate::models::PermissionMode,
        permissions: Vec<Value>,
        reply: ModeReply,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoteFor {
    RunningJobs,
    NextTurn,
}

// WHY: OpenCode runs the model when a background command ends, and it then goes on with the stopped
// work. A note posted without a resume waits for that run, or for the next message.
#[derive(Default)]
struct Stop {
    stands: bool,
    note: Option<String>,
    // WHY: a compaction runs ahead of a parked note, which then starts a reply nobody asked for, so
    // the note is taken back for it and is owed again after.
    owed: bool,
}

impl Stop {
    fn cut() -> Self {
        Self {
            stands: true,
            ..Self::default()
        }
    }

    fn compacting(&mut self) -> Option<String> {
        self.owed |= self.stands && self.note.is_some();
        self.note.take()
    }
}

impl Post {
    fn inbox_id(&self) -> Option<String> {
        match self {
            Post::Prompt { id, .. } | Post::Compact { id, .. } => Some(id.clone()),
            _ => None,
        }
    }

    fn instructs(&self) -> bool {
        match self {
            Post::Prompt { body, .. } => {
                !(body["text"].as_str()).is_some_and(crate::pipeline::from_hyprlayer)
            }
            other => matches!(other, Post::Command { .. }),
        }
    }

    fn renewed(&self, fresh: &str) -> Self {
        let named = |body: &Value| {
            let mut body = body.clone();
            body["id"] = json!(fresh);
            body
        };
        let id = fresh.to_string();
        match self {
            Post::Prompt { body, .. } => Post::Prompt {
                id,
                body: named(body),
            },
            Post::Compact { body, .. } => Post::Compact {
                id,
                body: named(body),
            },
            Post::Command { body, fallback, .. } => Post::Command {
                id,
                body: body.clone(),
                fallback: named(fallback),
            },
            other => other.clone(),
        }
    }
}

struct Core {
    root: String,
    // WHY: a session's events are numbered in order; up to this one, a read-back already holds their effect.
    family: HashMap<String, u64>,
    turn: Turn,
    asks: HashMap<String, Ask>,
    xlate: Translator,
    tx: broadcast::Sender<SessionEvent>,
    posts: mpsc::UnboundedSender<Post>,
    // WHY: a read-back starts after the newest of these, the last stored message of each run that ended.
    settled: HashSet<String>,
    known_items: HashSet<String>,
    stop: Stop,
    agent_rules: Vec<crate::agents::AgentRule>,
    permission_mode: Option<crate::models::PermissionMode>,
    user_webfetch: crate::opencode::permissions::UserWebFetchPolicy,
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
    fn send(&mut self, id: String, echo: SessionEvent, hold: bool, person: bool, post: Post) {
        self.post(post.clone());
        if self.turn.open && hold {
            self.turn.undelivered.push(Undelivered {
                id,
                inbox_id: post.inbox_id(),
                echo: Some(echo),
                person,
                post,
            });
            return;
        }
        self.emit_owed();
        self.emit(echo);
        if !self.turn.open {
            // A stop pressed with no turn open is not this new turn's.
            self.turn.stopping = false;
            self.open_turn();
        }
        self.turn.undelivered.push(Undelivered {
            id,
            inbox_id: post.inbox_id(),
            echo: None,
            person,
            post,
        });
    }

    fn move_shells(&mut self) {
        let waits = self.turn.undelivered.iter().any(|sent| {
            sent.person && sent.echo.is_some() && !matches!(sent.post, Post::Compact { .. })
        });
        let running = self.turn.shells.values().any(|moved| !moved);
        if waits && running {
            self.turn
                .shells
                .values_mut()
                .for_each(|moved| *moved = true);
            self.post(Post::Background);
        }
    }

    fn track_shell(&mut self, ev: &OcEvent) {
        let id = ev.str("id");
        match ev.kind.as_str() {
            "session.tool.progress" if ev.data.pointer("/metadata/shellID").is_some() => {
                self.turn.shells.entry(id.to_string()).or_default();
                self.move_shells();
            }
            "session.tool.success" | "session.tool.failed" => {
                self.turn.shells.remove(id);
            }
            _ => {}
        }
    }

    fn cut(&mut self) {
        let owners = self.withdraw_asks();
        self.post(Post::Cut);
        self.interrupt_each(owners);
    }

    // WHY: OpenCode may be reading a waiting message this moment and says so only by event, so
    // each is withdrawn first and only those it had not read are worth cutting its run for.
    fn recall(&mut self) {
        if !self.turn.recalled.is_empty() || !self.turn.returned.is_empty() {
            return;
        }
        let waiting: Vec<String> = self
            .turn
            .undelivered
            .iter()
            .filter(|sent| {
                sent.person
                    && sent.echo.is_some()
                    && !self.turn.stop_targets.contains(&sent.id)
                    && !self.turn.withdrawing.contains(&sent.id)
            })
            .map(|sent| sent.id.clone())
            .collect();
        for id in waiting {
            self.turn.recalled.insert(id.clone());
            self.post(Post::CancelInbox { id });
        }
    }

    fn resend_recalled(&mut self) {
        if !self.turn.recalled.is_empty() || self.turn.returned.is_empty() {
            return;
        }
        let returned = std::mem::take(&mut self.turn.returned);
        self.cut();
        let posts: Vec<Post> = self
            .turn
            .undelivered
            .iter_mut()
            .filter(|sent| returned.contains(&sent.id))
            .map(|sent| {
                let fresh = message_id();
                self.known_items.extend(sent.inbox_id.take());
                sent.post = sent.post.renewed(&fresh);
                sent.inbox_id = sent.post.inbox_id();
                sent.id = fresh;
                sent.post.clone()
            })
            .collect();
        posts.into_iter().for_each(|post| self.post(post));
    }

    fn open_turn(&mut self) {
        self.turn.open = true;
        self.turn.delivered = false;
    }

    /// OpenCode answered the prompt that sent it.
    fn admitted(&mut self, id: &str) {
        if self.turn.undelivered.iter().any(|sent| sent.id == id) {
            self.turn.admitted.insert(id.to_string());
        }
    }

    fn own_id(&self, item: &str) -> String {
        (self.turn.undelivered.iter())
            .find(|sent| sent.inbox_id.as_deref() == Some(item))
            .map_or(item, |sent| &sent.id)
            .to_string()
    }

    fn inbox_id(&self, id: &str) -> Option<String> {
        (self.turn.undelivered.iter())
            .find(|sent| sent.id == id)
            .map_or_else(|| Some(id.to_string()), |sent| sent.inbox_id.clone())
    }

    // WHY: OpenCode names a command's inbox item itself, and nothing on the item says which command it is.
    fn adopt(&mut self, item: &str) -> Option<String> {
        let known = self.known_items.contains(item)
            || (self.turn.undelivered.iter()).any(|sent| sent.inbox_id.as_deref() == Some(item));
        if known || self.turn.adopting.is_empty() {
            return None;
        }
        let id = self.turn.adopting.remove(0);
        if let Some(sent) = (self.turn.undelivered.iter_mut()).find(|sent| sent.id == id) {
            sent.inbox_id = Some(item.to_string());
            self.turn.admitted.insert(id.clone());
        }
        Some(id)
    }

    fn adopt_or_withdraw(&mut self, item: &str) {
        let Some(id) = self.adopt(item) else {
            return;
        };
        if !self.left_to_run(&id) {
            self.post(Post::CancelInbox { id });
        }
    }

    fn name_commands(&mut self, stored: &[Value], waiting: &[Value]) {
        for item in self.unsettled(stored).iter().rev().chain(waiting) {
            if stored_type(item) == "user" {
                self.adopt_or_withdraw(stored_id(item));
            }
        }
    }

    fn unsettled<'a>(&self, stored: &'a [Value]) -> &'a [Value] {
        let settled = stored
            .iter()
            .position(|message| self.settled.contains(stored_id(message)));
        &stored[..settled.unwrap_or(stored.len())]
    }

    fn sent_as_prompt(&mut self, id: &str) {
        self.turn.adopting.retain(|adopting| adopting != id);
        if let Some(sent) = (self.turn.undelivered.iter_mut()).find(|sent| sent.id == id) {
            sent.inbox_id = Some(id.to_string());
        }
    }

    fn take_undelivered(&mut self, id: &str) -> Option<Option<SessionEvent>> {
        self.turn.admitted.remove(id);
        self.turn.stop_targets.remove(id);
        self.turn.adopting.retain(|adopting| adopting != id);
        let at = self
            .turn
            .undelivered
            .iter()
            .position(|sent| sent.id == id)?;
        let sent = self.turn.undelivered.remove(at);
        self.known_items.extend(sent.inbox_id);
        Some(sent.echo)
    }

    fn echoed_undelivered(&self) -> bool {
        self.turn.undelivered.iter().any(|sent| sent.echo.is_none())
    }

    fn enqueued(&mut self, ev: &OcEvent, covered: bool) {
        match ev.data.pointer("/item/type").and_then(Value::as_str) {
            Some("synthetic") => self.note_again(NoteFor::NextTurn),
            Some("user") if !covered => self.adopt_or_withdraw(ev.str("inboxID")),
            _ => {}
        }
    }

    fn delivered(&mut self, item: &str) {
        let id = self.own_id(item);
        let id = id.as_str();
        self.known_items.insert(item.to_string());
        let Some(held) = self.take_undelivered(id) else {
            return;
        };
        self.turn.withdrawing.remove(id);
        self.turn.stop_cancels.remove(id);
        self.turn.recalled.remove(id);
        self.emit_owed();
        if let Some(echo) = held {
            self.emit(echo);
        }
        if !self.turn.open {
            self.open_turn();
        }
        self.turn.delivered = true;
        self.resend_recalled();
    }

    fn cancelled(&mut self, item: &str) {
        let id = self.own_id(item);
        let id = id.as_str();
        let recalled = self.turn.recalled.remove(id);
        if self.turn.withdrawing.remove(id) {
            self.take_undelivered(id);
            self.turn.withdrawn.insert(id.to_string());
            self.resend_recalled();
            return;
        }
        if self.turn.returned.contains(id) {
            return;
        }
        if recalled {
            self.turn.admitted.remove(id);
            self.turn.returned.insert(id.to_string());
            self.resend_recalled();
            return;
        }
        self.turn.stop_cancels.remove(id);
        match self.take_undelivered(id) {
            Some(Some(echo)) => self.show(declined_message(&echo).into_iter().collect()),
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
        if self.turn.recalled.remove(id) {
            self.resend_recalled();
        }
    }

    fn withdrawals_pending(&self) -> bool {
        self.turn
            .undelivered
            .iter()
            .any(|sent| self.turn.stop_cancels.contains(&sent.id))
    }

    fn settle_owed(&mut self) {
        if !self.withdrawals_pending() {
            self.emit_owed();
        }
    }

    fn emit_owed(&mut self) {
        if let Some(status) = self.turn.done_owed.take()
            && std::mem::take(&mut self.turn.shown_since_end)
        {
            self.emit(self.xlate.ended_as(&status));
        }
    }

    fn emit_all(&self, events: impl IntoIterator<Item = SessionEvent>) {
        for event in events {
            self.emit(event);
        }
    }

    fn show(&mut self, content: Vec<SessionEvent>) {
        self.turn.shown_since_end |= content
            .iter()
            .any(|event| !matches!(event, SessionEvent::PlanModeChanged { .. }));
        self.emit_all(content);
    }

    fn execution_end(&mut self, outcome: Outcome, error: Option<&Value>) {
        let text = self.xlate.close_text(None);
        self.show(text);
        self.turn.executing = false;
        self.turn.shells.clear();
        self.settled.extend(self.turn.step.take());
        self.decline_owned(&self.root.clone(), |_| true);
        let ours = (self.turn.open && self.turn.delivered) || self.turn.stopping;
        let failed = outcome == Outcome::Failed;
        if ours || self.lone_end_due() || (failed && !self.turn.open) {
            let outcome = if self.turn.stopping {
                Outcome::Interrupted
            } else {
                outcome
            };
            if outcome == Outcome::Failed {
                self.emit(failure_text(error));
            }
            self.finish(outcome.status());
        }
    }

    fn lone_end_due(&self) -> bool {
        !self.turn.open && self.turn.shown_since_end && self.turn.done_owed.is_none()
    }

    fn left_to_run(&self, id: &str) -> bool {
        let withdrawing = [
            &self.turn.stop_targets,
            &self.turn.recalled,
            &self.turn.withdrawing,
        ];
        !withdrawing.iter().any(|ids| ids.contains(id))
    }

    // WHY: the run a wake starts reads all that waits, a message being taken back too.
    fn wakes(&mut self, item: &str) -> bool {
        self.turn.wake_held |= !self.turn.withdrawing.is_empty();
        !self.turn.wake_held
            && (self.turn.undelivered.iter())
                .any(|sent| sent.inbox_id.as_deref() == Some(item) && self.left_to_run(&sent.id))
    }

    fn taken_back(&mut self, id: &str) -> bool {
        self.turn.withdrawing.remove(id);
        // WHY: `executing` may stand for a run that has ended, whose late events are still to be read.
        if self.turn.withdrawing.is_empty() && std::mem::take(&mut self.turn.wake_held) {
            self.post(Post::Wake);
        }
        self.turn.withdrawn.remove(id)
    }

    // WHY: a message a second run also left unread is handed back, so a run that keeps failing is not
    // woken forever, and one a stop is withdrawing is left to the stop.
    fn wake_parked(&mut self) {
        let parked: Vec<(String, bool)> = (self.turn.undelivered.iter())
            .filter(|sent| self.left_to_run(&sent.id))
            .map(|sent| (sent.id.clone(), sent.echo.is_some()))
            .collect();
        let mut wake = !self.turn.withdrawing.is_empty();
        for (id, held) in parked {
            if !self.turn.admitted.contains(&id) || self.turn.woken.insert(id.clone()) {
                wake = true;
                continue;
            }
            if held {
                self.turn.stop_cancels.insert(id.clone());
            }
            self.post(Post::CancelInbox { id });
        }
        if wake {
            self.post(Post::Wake);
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
            self.turn.shown_since_end = true;
        } else {
            self.emit(self.xlate.ended_as(status));
            self.turn.shown_since_end = false;
        }
        self.turn.open = false;
        self.turn.delivered = false;
        self.turn.stopping = false;
    }

    fn stop_missed(&mut self) {
        if self.turn.stopping && !self.turn.executing {
            // WHY: a message the stop hands back needs an end after it, a turn open or not.
            if self.turn.open || self.lone_end_due() || self.withdrawals_pending() {
                self.finish("interrupted");
            }
            self.turn.stopping = false;
        }
    }

    fn withdraw_asks(&mut self) -> Vec<String> {
        let mut owners: Vec<String> = self.asks.values().map(|ask| ask.owner.clone()).collect();
        owners.sort();
        owners.dedup();
        let mut asks: Vec<String> = self.asks.keys().cloned().collect();
        asks.sort();
        for id in asks {
            if let Some(ask) = self.asks.remove(&id) {
                self.emit(withdrawal(&id, &ask));
            }
        }
        owners.retain(|owner| *owner != self.root);
        owners
    }

    // WHY: a subagent waiting on the user stops with the turn, so no ask outlives it.
    fn interrupt_each(&self, owners: Vec<String>) {
        for owner in owners {
            self.post(Post::Interrupt { session: owner });
        }
    }

    fn hand_back_recalled(&mut self) {
        self.turn.recalled.clear();
        let returned = std::mem::take(&mut self.turn.returned);
        let ids: Vec<String> = self
            .turn
            .undelivered
            .iter()
            .filter(|sent| returned.contains(&sent.id))
            .map(|sent| sent.id.clone())
            .collect();
        for id in ids {
            let echo = self.take_undelivered(&id).flatten();
            self.show(
                echo.as_ref()
                    .and_then(declined_message)
                    .into_iter()
                    .collect(),
            );
        }
    }

    fn stop(&mut self) {
        self.hand_back_recalled();
        let owners = self.withdraw_asks();
        let undelivered: Vec<(String, bool)> = self
            .turn
            .undelivered
            .iter()
            .map(|sent| (sent.id.clone(), sent.echo.is_some()))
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
        self.post(Post::Interrupt {
            session: self.root.clone(),
        });
        self.interrupt_each(owners);
    }

    fn post_failed(&mut self, id: &str, error: &str) {
        tracing::warn!("opencode prompt failed: {error}");
        match self.take_undelivered(id) {
            Some(Some(echo)) => self.show(declined_message(&echo).into_iter().collect()),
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

    fn handle_webfetch_ask(&mut self, id: &str, owner: &str, data: &Value) -> bool {
        if self.agent_rules.is_empty()
            || id.is_empty()
            || data.get("action").and_then(Value::as_str) != Some("webfetch")
        {
            return false;
        }
        let urls: Vec<&str> = data
            .get("resources")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if urls.is_empty() {
            return false;
        }
        let dont_ask = self.permission_mode == Some(crate::models::PermissionMode::DontAsk);
        let mut any_ask = false;
        for url in &urls {
            let input = json!({ "url": url });
            let verdict = crate::agent_protections::evaluate_rules_for_harness(
                &self.agent_rules,
                "WebFetch",
                Some(&input),
                std::path::Path::new("."),
                self.permission_mode,
                Some(Harness::Opencode),
            );
            let user_effect = self.user_webfetch.effect_for(url);
            match verdict {
                Some(crate::agent_protections::RuleVerdict::Deny(_)) => {
                    self.post(Post::PermissionReply {
                        owner: owner.to_string(),
                        id: id.to_string(),
                        decision: "reject",
                    });
                    return true;
                }
                Some(crate::agent_protections::RuleVerdict::Ask(_)) => {
                    if dont_ask {
                        self.post(Post::PermissionReply {
                            owner: owner.to_string(),
                            id: id.to_string(),
                            decision: "reject",
                        });
                        return true;
                    }
                    any_ask = true;
                }
                Some(crate::agent_protections::RuleVerdict::Allow) => {
                    if user_effect == crate::opencode::permissions::WebFetchEffect::Deny {
                        self.post(Post::PermissionReply {
                            owner: owner.to_string(),
                            id: id.to_string(),
                            decision: "reject",
                        });
                        return true;
                    }
                }
                None => match user_effect {
                    crate::opencode::permissions::WebFetchEffect::Deny => {
                        self.post(Post::PermissionReply {
                            owner: owner.to_string(),
                            id: id.to_string(),
                            decision: "reject",
                        });
                        return true;
                    }
                    crate::opencode::permissions::WebFetchEffect::Ask => {
                        if dont_ask {
                            self.post(Post::PermissionReply {
                                owner: owner.to_string(),
                                id: id.to_string(),
                                decision: "reject",
                            });
                            return true;
                        }
                        any_ask = true;
                    }
                    crate::opencode::permissions::WebFetchEffect::Allow => {}
                },
            }
        }
        if any_ask {
            return false;
        }
        self.post(Post::PermissionReply {
            owner: owner.to_string(),
            id: id.to_string(),
            decision: "once",
        });
        true
    }

    fn handle_permission_ask(&mut self, id: &str, owner: &str, data: &Value) {
        if self.handle_webfetch_ask(id, owner, data) {
            return;
        }
        if !self.agent_rules.is_empty()
            && !id.is_empty()
            && data.get("action").and_then(Value::as_str) == Some("shell")
        {
            let cmd: String = data
                .get("resources")
                .and_then(Value::as_array)
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let verdict = crate::agent_protections::evaluate_shell_rules(
                &self.agent_rules,
                &cmd,
                self.permission_mode,
            );
            let auto_decision =
                if self.permission_mode == Some(crate::models::PermissionMode::DontAsk) {
                    Some("reject")
                } else {
                    match verdict {
                        Some(crate::agent_protections::RuleVerdict::Deny(_)) => Some("reject"),
                        Some(crate::agent_protections::RuleVerdict::Allow) => {
                            match self.permission_mode {
                                Some(crate::models::PermissionMode::Plan) => None,
                                _ => Some("once"),
                            }
                        }
                        Some(crate::agent_protections::RuleVerdict::Ask(_)) => None,
                        None => match self.permission_mode {
                            Some(
                                crate::models::PermissionMode::BypassPermissions
                                | crate::models::PermissionMode::Auto,
                            ) => Some("once"),
                            _ => None,
                        },
                    }
                };
            if let Some(decision) = auto_decision {
                self.post(Post::PermissionReply {
                    owner: owner.to_string(),
                    id: id.to_string(),
                    decision,
                });
                return;
            }
        }
        let ask = permission_ask(data);
        self.asked(id, owner, AskKind::Permission, ask);
    }

    fn asked(&mut self, id: &str, owner: &str, kind: AskKind, ask: SessionEvent) {
        if id.is_empty() || self.asks.contains_key(id) {
            return;
        }
        let owner = owner.to_string();
        let listed = false;
        let ask_open = Ask {
            owner,
            kind,
            listed,
        };
        self.asks.insert(id.to_string(), ask_open);
        self.show(vec![ask]);
    }

    fn take_ask(&mut self, id: &str, allow: bool, by: Option<ClientRef>) -> Option<Ask> {
        let ask = self.asks.remove(id)?;
        self.emit(closing(id, &ask, allow, by));
        Some(ask)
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
    fn decline_owned(&mut self, owner: &str, dropped: impl Fn(&Ask) -> bool) {
        let mut gone: Vec<String> = self
            .asks
            .iter()
            .filter(|(_, ask)| ask.owner == owner && dropped(ask))
            .map(|(id, _)| id.clone())
            .collect();
        gone.sort();
        for id in gone {
            self.take_ask(&id, false, None);
        }
    }

    fn take(&mut self, ev: &OcEvent) {
        let from = ev.session().unwrap_or_default().to_string();
        if ev.kind == "session.created" {
            let parent = ev.str("parentID");
            if !parent.is_empty() && self.family.contains_key(parent) {
                self.family.entry(from.clone()).or_default();
            }
        }
        let Some(read) = self.family.get(&from).copied() else {
            return;
        };
        let covered = ev.seq.is_some_and(|seq| seq <= read);
        let outcome = Outcome::of(&ev.kind);
        // WHY: asks carry no number, and one asked before a read-back that found its run over is stale.
        let no_run = from == self.root && !self.turn.executing && !self.turn.open;
        match ev.kind.as_str() {
            "permission.asked" | "form.created" if no_run => return,
            "permission.asked" => {
                self.handle_permission_ask(ev.str("id"), &from, &ev.data);
                return;
            }
            "permission.replied" => {
                self.take_ask(ev.str("requestID"), ev.str("reply") != "reject", None);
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
                self.take_ask(ev.str("id"), true, None);
                return;
            }
            _ => {}
        }
        if outcome.is_some() && (covered || from != self.root) {
            self.decline_owned(&from, |ask| !(covered && ask.listed));
        }
        if from != self.root {
            let content = self.xlate.child(&from, ev);
            self.emit_all(content);
            return;
        }
        match ev.kind.as_str() {
            "session.inbox.enqueued" => self.enqueued(ev, covered),
            "session.inbox.delivered" => self.delivered(ev.str("inboxID")),
            "session.inbox.cancelled" => self.cancelled(ev.str("inboxID")),
            "session.execution.started" if !covered => {
                self.turn.executing = true;
                self.turn.step = None;
            }
            "session.step.started" | "session.step.failed" if !covered => {
                // WHY: a read-back shows no run until it has read a message, yet covers its start.
                self.turn.executing = true;
                self.turn.step = Some(ev.str("assistantMessageID").to_string());
            }
            "session.step.started" => return,
            _ if !covered => self.track_shell(ev),
            _ => {}
        }
        let content = self.xlate.content(ev);
        self.show(content);
        if let Some(outcome) = outcome.filter(|_| !covered) {
            self.note_again(NoteFor::RunningJobs);
            let folded = !self.settled.insert(idle_id(&ev.id))
                || (outcome == Outcome::Interrupted && self.step_settled());
            if folded {
                self.end_folded(outcome);
            } else {
                self.wake_parked();
                self.execution_end(outcome, ev.data.get("error"));
            }
        }
    }

    fn note_again(&self, why: NoteFor) {
        if self.stop.owed {
            self.post(Post::Note(why));
        }
    }

    fn step_settled(&self) -> bool {
        let step = self.turn.step.as_ref();
        step.is_some_and(|step| self.settled.contains(step))
    }

    fn end_folded(&mut self, outcome: Outcome) {
        self.turn.executing = false;
        self.turn.stopping &= self.turn.open;
        self.decline_owned(&self.root.clone(), |ask| !ask.listed);
        if self.lone_end_due() {
            self.finish(outcome.status());
        }
    }

    fn resync(&mut self, seen: ReadBack) {
        let ReadBack {
            covered,
            idle,
            inbox,
            admitted,
            messages,
            asks,
        } = seen;
        for (session, seq) in covered {
            let read = self.family.entry(session).or_default();
            *read = seq.max(*read);
        }
        self.xlate.forget_open_text();
        let new = self.unsettled(&messages).len();
        self.name_commands(&messages, &inbox);
        let kept: HashSet<&str> = inbox.iter().chain(&messages).map(stored_id).collect();
        // WHY: with older messages unread, one that left the inbox may be among them.
        let older_unread = new == RESYNC_MESSAGES;
        let left_inbox: Vec<String> = admitted
            .into_iter()
            .filter(|id| match self.inbox_id(id) {
                Some(item) => !kept.contains(item.as_str()),
                None => older_unread,
            })
            .collect();
        let (read, withdrawn) = if older_unread {
            (left_inbox, Vec::new())
        } else {
            (Vec::new(), left_inbox)
        };
        for id in read {
            self.delivered(&id);
        }
        for id in withdrawn {
            self.cancelled(&id);
        }
        let mut ended = false;
        for message in messages[..new].iter().rev() {
            let id = stored_id(message);
            match stored_type(message) {
                "user" | "synthetic" | "compaction" => {
                    self.delivered(id);
                    self.turn.executing = true;
                }
                "assistant" => {
                    self.turn.executing = true;
                    let content = self.xlate.replay(message);
                    self.show(content);
                    self.turn.step = Some(id.to_string());
                    // WHY: a run ends with the step it aborts, and OpenCode up to 2.4.2 may store no end.
                    if step_aborted(message) {
                        self.execution_end(Outcome::Interrupted, None);
                        self.turn.step = Some(id.to_string());
                        ended = true;
                    }
                }
                "idle" => {
                    self.settled.insert(id.to_string());
                    self.execution_end(Outcome::of_idle(message), message.get("error"));
                    ended = true;
                }
                _ => {}
            }
        }
        // WHY: OpenCode up to 2.4.2 stores no end for a run a refused ask ended.
        let unstored = idle && (self.turn.executing || (self.turn.open && self.turn.delivered));
        if ended || unstored {
            self.wake_parked();
        }
        if unstored {
            self.execution_end(Outcome::Interrupted, None);
        }
        let gone: Vec<String> = self
            .asks
            .keys()
            .filter(|id| !asks.iter().any(|(listed, _, _)| listed == *id))
            .cloned()
            .collect();
        for id in gone {
            self.take_ask(&id, false, None);
        }
        for (id, owner, ask) in asks {
            match ask {
                Listed::Permission(data) => {
                    self.handle_permission_ask(&id, &owner, &data);
                }
                Listed::Form(form) => {
                    let kind = AskKind::Form(form_fields(&form));
                    self.asked(&id, &owner, kind, form_ask(&form));
                }
            }
        }
        self.asks.values_mut().for_each(|ask| ask.listed = true);
    }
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

fn step_aborted(message: &Value) -> bool {
    message.pointer("/error/type").and_then(Value::as_str) == Some("aborted")
}

// WHY: OpenCode stores a run's end as an `idle` message under its event's id, the prefix swapped.
fn idle_id(event: &str) -> String {
    event.replacen("evt_", "msg_", 1)
}

enum Listed {
    Permission(Value),
    Form(Value),
}

struct ReadBack {
    covered: HashMap<String, u64>,
    idle: bool,
    inbox: Vec<Value>,
    admitted: HashSet<String>,
    /// Newest first.
    messages: Vec<Value>,
    asks: Vec<(String, String, Listed)>,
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
    let now = crate::opencode::runtime::now_ms().wrapping_mul(0x1000);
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
    rewound: bool,
    permissions_for_mode: Option<crate::opencode::runtime::OpenCodePermissionsForMode>,
}

impl OpenCodeDriver {
    pub async fn spawn(
        server: Arc<OpenCodeServer>,
        cwd: &str,
        model: Option<String>,
        resume: Option<&str>,
        owed_cut: Option<&OwedCut>,
        opts: OpenCodeSessionOpts,
    ) -> Result<(Arc<Self>, broadcast::Receiver<SessionEvent>), String> {
        let model = model.as_deref().and_then(parse_model);
        let (session_id, lost) = match resume {
            Some(id) => match server.missing_session(id).await? {
                None => (id.to_string(), None),
                Some(status) => (
                    server.create_session(cwd, model.as_ref(), &opts).await?,
                    Some((id, status)),
                ),
            },
            None => (
                server.create_session(cwd, model.as_ref(), &opts).await?,
                None,
            ),
        };
        let resumed = lost.is_none() && resume.is_some();
        let mut agent_prompt_id = None;
        if resumed && opts.update_permissions {
            server
                .patch_permissions(&session_id, &opts.permissions)
                .await?;
        }
        if !resumed && let Some(prompt) = opts.system_prompt.as_deref().filter(|p| !p.is_empty()) {
            let id = message_id();
            server
                .post_synthetic(&session_id, &id, prompt, "agent")
                .await?;
            agent_prompt_id = Some(id);
        }
        let rewound = match owed_cut.filter(|_| resumed) {
            Some(cut) => {
                stopped_there(&server, &session_id).await;
                revert(&server, &session_id, cut).await.unwrap_or_else(|e| {
                    tracing::warn!("opencode session {session_id} was not reverted: {e}");
                    false
                })
            }
            None => true,
        };
        let newest = match resumed {
            true => stored_messages(&server, &session_id, 1).await,
            false => Ok(Vec::new()),
        };
        // WHY: a launch that fails puts the removed rows back, which a session reverted by now has lost.
        let newest = match newest {
            Err(e) if owed_cut.is_some() => {
                tracing::warn!("opencode session {session_id}: newest message not read: {e}");
                Vec::new()
            }
            newest => newest?,
        };
        let settled = newest
            .iter()
            .map(|message| stored_id(message).to_string())
            .chain(agent_prompt_id)
            .collect();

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
        let core = Arc::new(StdMutex::new(Core {
            root: session_id.clone(),
            family: HashMap::from([(session_id.clone(), 0)]),
            turn: Turn::default(),
            asks: HashMap::new(),
            xlate: Translator::default(),
            tx: events.clone(),
            posts,
            settled,
            known_items: HashSet::new(),
            stop: Stop::default(),
            agent_rules: opts.agent_rules,
            permission_mode: opts.permission_mode,
            user_webfetch: opts.user_webfetch,
        }));
        if let (true, Some(model)) = (resumed, &model) {
            let mut m = model_ref(model);
            if let Some(variant) = opts.effort.as_deref().filter(|e| !e.is_empty()) {
                m["variant"] = json!(variant);
            }
            lock(&core).post(Post::Model { model: m });
        }
        let stop_missed = Arc::new(Notify::new());
        spawn_posts(&server, &session_id, &core, stop_missed.clone(), queued);

        let task = spawn_filter(&server, core.clone(), stop_missed, events.clone());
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
            rewound,
            permissions_for_mode: opts.permissions_for_mode,
        });
        Ok((driver, primary_rx))
    }

    /// Stops the run and withdraws the messages it has not read before a relaunch reuses the
    /// session; the next driver on it waits for this.
    fn end(&self, outcome: ExitOutcome) {
        let (held, stopping, owed): (Vec<String>, bool, bool) = {
            let core = lock(&self.core);
            let held = (core.turn.undelivered.iter()).filter_map(|sent| sent.inbox_id.clone());
            (held.collect(), core.turn.stopping, core.stop.owed)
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
            match interrupt.timeout(STOP_WAIT).send().await {
                Ok(resp) => {
                    if owed || (cut_a_run(resp).await == Some(true) && stopping) {
                        note_stop(&server, &session, NoteFor::RunningJobs).await;
                    }
                }
                Err(e) => tracing::warn!("opencode interrupt of {session} failed: {e}"),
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

    fn send_message(&self, message: Message<'_>) -> MutexGuard<'_, Core> {
        let Message {
            text,
            prompt_name,
            client_message_id,
        } = message;
        self.send(text, None, prompt_name, client_message_id, true)
    }

    fn send(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
        person: bool,
    ) -> MutexGuard<'_, Core> {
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
        core.send(id, echo, client_message_id.is_some(), person, post);
        core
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
    stop_missed: Arc<Notify>,
    mut queued: mpsc::UnboundedReceiver<Post>,
) {
    let server = server.clone();
    let session = session.to_string();
    let tasks = server.clone();
    // Weak: the core holds this queue's sender, so a strong hold would keep both, and the
    // server, alive after the driver is gone.
    let core = Arc::downgrade(core);
    tasks.spawn(async move {
        stopped_there(&server, &session).await;
        while let Some(post) = queued.recv().await {
            send_post(&server, &session, &core, &stop_missed, post).await;
        }
    });
}

async fn send_post(
    server: &OpenCodeServer,
    session: &str,
    core: &Weak<StdMutex<Core>>,
    stop_missed: &Notify,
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
    let stop = |change: &mut dyn FnMut(&mut Stop)| {
        if let Some(core) = core.upgrade() {
            change(&mut lock(&core).stop);
        }
    };
    let note = async |why: NoteFor| {
        let posted = note_stop(server, session, why).await;
        stop(&mut |s| {
            s.owed = false;
            s.note = posted.clone();
        });
    };
    if post.instructs() {
        stop(&mut |s| *s = Stop::default());
    }
    match post {
        Post::Prompt { id, body } => {
            let mut unsaid = false;
            stop(&mut |s| unsaid = s.stands && s.note.is_none());
            if unsaid {
                note(NoteFor::NextTurn).await;
            }
            match sent(post_json(format!("/session/{session}/prompt"), body)).await {
                Ok(_) => with_core(&|c| c.admitted(&id)),
                Err(e) => with_core(&|c| c.post_failed(&id, &e.to_string())),
            }
        }
        Post::Compact { id, body } => {
            let mut parked = None;
            stop(&mut |s| parked = s.compacting());
            if let Some(note) = parked {
                let path = format!("/session/{session}/inbox/{note}");
                let withdrawn = sent(server.request(reqwest::Method::DELETE, &path)).await;
                if let Err(e) = withdrawn {
                    tracing::debug!("opencode had read the note of {session}'s stop: {e}");
                }
            }
            match sent(post_json(format!("/session/{session}/compact"), body)).await {
                Ok(_) => with_core(&|c| c.admitted(&id)),
                Err(e) => {
                    with_core(&|c| c.post_failed(&id, &e.to_string()));
                    with_core(&|c| c.note_again(NoteFor::RunningJobs));
                }
            }
        }
        Post::StayStopped => {
            let parked = parked_note(server, session).await;
            stop(&mut |s| {
                s.stands = true;
                s.note = parked.clone();
            });
        }
        Post::Note(why) => {
            let mut owed = false;
            stop(&mut |s| owed = s.owed);
            if owed {
                note(why).await;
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
                with_core(&|c| c.sent_as_prompt(&id));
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
                Ok(resp) => match cut_a_run(resp).await {
                    Some(false) if target == session => {
                        stop_missed.notify_one();
                        with_core(&|c| c.note_again(NoteFor::RunningJobs));
                    }
                    Some(true) if target == session => {
                        stop(&mut |s| *s = Stop::cut());
                        note(NoteFor::RunningJobs).await;
                    }
                    _ => {}
                },
                Err(e) => tracing::warn!("opencode interrupt of {target} failed: {e}"),
            }
        }
        Post::Background => background(server, session).await,
        Post::Cut => {
            background(server, session).await;
            let path = format!("/session/{session}/interrupt");
            let request = server.request(reqwest::Method::POST, &path);
            if let Err(e) = sent(request.query(&[("resume", "false")])).await {
                tracing::warn!("opencode cut of {session} failed: {e}");
            }
        }
        Post::CancelInbox { id } => {
            let item = || core.upgrade().and_then(|c| lock(&c).inbox_id(&id));
            // WHY: a stopped command is withdrawn before a later send starts a run that reads it.
            let looked_up = match item() {
                Some(_) => Ok(()),
                None => waiting(server, session, core).await.map(drop),
            };
            let found = looked_up
                .and_then(|()| item().ok_or_else(|| "OpenCode holds no such message".to_string()));
            let withdrawn = match found {
                Ok(item) => {
                    let path = format!("/session/{session}/inbox/{item}");
                    let request = server.request(reqwest::Method::DELETE, &path);
                    sent(request).await.map(drop).map_err(|e| e.to_string())
                }
                Err(e) => Err(e),
            };
            if let Err(e) = withdrawn {
                tracing::warn!("opencode inbox cancel of {id} failed: {e}");
                with_core(&|c| c.cancel_failed(&id));
            }
        }
        Post::Wake => {
            let held = match waiting(server, session, core).await {
                Ok(held) => held,
                Err(e) => {
                    tracing::warn!("opencode inbox of {session} could not be read to wake it: {e}");
                    return;
                }
            };
            // WHY: only a change of delivery to `steer` starts a run, and what waits is already `steer`.
            // One may leave the inbox under this, and a run reads the newest last.
            for item in held.iter().rev().map(stored_id) {
                if !core.upgrade().is_some_and(|c| lock(&c).wakes(item)) {
                    continue;
                }
                let path = format!("/session/{session}/inbox/{item}");
                let deliver = async |delivery: &str| {
                    let change = server.request(reqwest::Method::PATCH, &path);
                    sent(change.json(&json!({ "delivery": delivery })))
                        .await
                        .inspect_err(|e| late_or_failed(&format!("inbox wake of {item}"), e))
                };
                let _ = deliver("queue").await;
                if deliver("steer").await.is_ok() {
                    return;
                }
            }
        }
        Post::Model { model } => {
            let body = json!({ "model": model });
            if let Err(e) = sent(post_json(format!("/session/{session}/model"), body)).await {
                tracing::warn!("opencode model switch failed: {e}");
            }
        }
        Post::Permissions {
            mode,
            permissions,
            reply,
        } => {
            let path = format!("/session/{session}");
            let change = server.request(reqwest::Method::PATCH, &path);
            let outcome = match sent(change.json(&json!({ "permissions": permissions }))).await {
                Ok(_) => {
                    with_core(&|c| c.emit(SessionEvent::PermissionModeChanged { mode }));
                    Ok(())
                }
                Err(e) => {
                    tracing::warn!("opencode permission switch failed: {e}");
                    let detail = format!(
                        "OpenCode could not change permission mode: {}",
                        e.without_url()
                    );
                    with_core(&|c| {
                        c.emit(SessionEvent::ProtocolError {
                            detail: detail.clone(),
                            raw: String::new(),
                        });
                    });
                    Err(detail)
                }
            };
            if let Ok(mut slot) = reply.lock()
                && let Some(tx) = slot.take()
            {
                let _ = tx.send(outcome);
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
            }
        }
        Post::FormReply { owner, id, answer } => {
            let path = format!("/session/{owner}/form/{id}/reply");
            if let Err(e) = sent(post_json(path, json!({ "answer": answer }))).await {
                late_or_failed(&format!("form reply {id}"), &e);
            }
        }
        Post::FormCancel { owner, id } => {
            let path = format!("/session/{owner}/form/{id}");
            if let Err(e) = sent(server.request(reqwest::Method::DELETE, &path)).await {
                late_or_failed(&format!("form cancel {id}"), &e);
            }
        }
    }
}

// WHY: OpenCode answers these 409 once a message was read or a form settled, which the driver can't rule out.
fn late_or_failed(what: &str, error: &reqwest::Error) {
    if error.status() == Some(reqwest::StatusCode::CONFLICT) {
        tracing::debug!("opencode {what} came too late: {error}");
    } else {
        tracing::warn!("opencode {what} failed: {error}");
    }
}

async fn cut_a_run(interrupted: reqwest::Response) -> Option<bool> {
    let body: Value = interrupted.json().await.unwrap_or(Value::Null);
    body.get("interrupted")
        .or_else(|| body.pointer("/data/interrupted"))
        .and_then(Value::as_bool)
}

// WHY: a command a subagent left running wakes it, and what it then says runs the model here.
async fn note_stop(server: &OpenCodeServer, session: &str, why: NoteFor) -> Option<String> {
    let running = format!("/experimental/job?sessionID={session}&descendants=true");
    if why == NoteFor::RunningJobs
        && (list(server, &running).await).is_ok_and(|jobs| jobs.is_empty())
    {
        return None;
    }
    let id = message_id();
    let noted = server
        .request(
            reqwest::Method::POST,
            &format!("/session/{session}/synthetic"),
        )
        .json(&json!({ "id": id, "text": STOPPED, "description": "stopped", "resume": false }))
        .timeout(RESYNC_WAIT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    noted
        .inspect_err(|e| {
            tracing::warn!("opencode session {session} was not told it was stopped: {e}")
        })
        .ok()
        .map(|_| id)
}

async fn waiting(
    server: &OpenCodeServer,
    session: &str,
    core: &Weak<StdMutex<Core>>,
) -> Result<Vec<Value>, String> {
    let read = async {
        let held = list(server, &format!("/session/{session}/inbox")).await?;
        let unnamed = core
            .upgrade()
            .is_some_and(|c| !lock(&c).turn.adopting.is_empty());
        if unnamed {
            let stored = stored_messages(server, session, RESYNC_MESSAGES).await?;
            if let Some(core) = core.upgrade() {
                lock(&core).name_commands(&stored, &held);
            }
        }
        Ok(held)
    };
    tokio::time::timeout(RESYNC_WAIT, read)
        .await
        .unwrap_or_else(|_| Err("no answer in time".to_string()))
}

async fn parked_note(server: &OpenCodeServer, session: &str) -> Option<String> {
    let waiting = list(server, &format!("/session/{session}/inbox")).await;
    waiting
        .ok()?
        .iter()
        .find(|item| item.pointer("/payload/text").and_then(Value::as_str) == Some(STOPPED))
        .and_then(|item| item.get("id")?.as_str().map(str::to_string))
}

async fn background(server: &OpenCodeServer, session: &str) {
    let path = format!("/session/{session}/background");
    let moved = server
        .request(reqwest::Method::POST, &path)
        .timeout(RESYNC_WAIT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    if let Err(e) = moved {
        tracing::warn!("opencode did not move the running command of {session}: {e}");
    }
}

/// Reads the server's event stream for this session until the driver ends or the server exits.
fn spawn_filter(
    server: &Arc<OpenCodeServer>,
    core: Shared,
    stop_missed: Arc<Notify>,
    events: broadcast::Sender<SessionEvent>,
) -> tokio::task::JoinHandle<()> {
    let mut sse = server.subscribe();
    let mut exit = server.exit_watch();
    let reader = server.clone();
    let translate = async move {
        loop {
            let after_stop = tokio::select! {
                () = stop_missed.notified() => true,
                next = sse.recv() => match next {
                    Ok(ev) if ev.kind != "server.connected" => {
                        lock(&core).take(&ev);
                        continue;
                    }
                    // WHY: OpenCode starts every event stream with it, so one here follows a gap.
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => false,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            let (root, family, admitted) = {
                let core = lock(&core);
                (
                    core.root.clone(),
                    core.family.keys().cloned().collect(),
                    core.turn.admitted.clone(),
                )
            };
            let seen = read_back(&reader, &root, family, &admitted).await;
            let mut core = lock(&core);
            match seen {
                Ok(seen) => core.resync(seen),
                Err(e) => {
                    tracing::warn!("opencode session {root} could not be read back: {e}");
                    if after_stop {
                        core.turn.executing = false;
                    }
                }
            }
            if after_stop {
                core.stop_missed();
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

// WHY: OpenCode answers each route at its own moment, so only reads the log did not move under agree.
// Past the last try, the read stands as of where it began: later events come live, and repeat harmlessly.
async fn read_back(
    server: &OpenCodeServer,
    root: &str,
    family: Vec<String>,
    admitted: &HashSet<String>,
) -> Result<ReadBack, String> {
    let deadline = tokio::time::Instant::now() + READ_BACK_WAIT;
    let mut last = Err("no answer in time".to_string());
    let mut moved = 0;
    while moved < RESYNC_TRIES {
        let read = ReadBack::read(server, root, &family, admitted);
        match tokio::time::timeout_at(deadline, read).await {
            Ok(Ok((seen, true))) => return Ok(seen),
            Ok(Ok((seen, false))) => {
                last = Ok(ReadBack {
                    idle: false,
                    ..seen
                });
                moved += 1;
                tokio::time::sleep(RESYNC_PAUSE * moved).await;
            }
            Ok(Err(e)) => {
                last = last.or(Err(e));
                tokio::time::sleep(RESYNC_PAUSE * RESYNC_TRIES).await;
            }
            Err(_) => break,
        }
    }
    last
}

impl ReadBack {
    async fn read(
        server: &OpenCodeServer,
        root: &str,
        family: &[String],
        admitted: &HashSet<String>,
    ) -> Result<(Self, bool), String> {
        let from = log_end(server, root).await;
        let inbox = list(server, &format!("/session/{root}/inbox")).await?;
        let active = server.get_data("/session/active").await?;
        let messages = stored_messages(server, root, RESYNC_MESSAGES).await?;
        let mut covered: HashMap<String, u64> =
            from.iter().map(|seq| (root.to_string(), *seq)).collect();
        let mut asks = Vec::new();
        for member in family {
            if member != root {
                let seq = log_end(server, member).await;
                if seq.is_none() && server.missing_session(member).await?.is_some() {
                    continue;
                }
                covered.extend(seq.map(|seq| (member.clone(), seq)));
            }
            for (route, listed) in [
                ("permission", Listed::Permission as fn(Value) -> Listed),
                ("form", Listed::Form),
            ] {
                let open = list(server, &format!("/session/{member}/{route}")).await?;
                asks.extend(
                    open.into_iter()
                        .map(|ask| (stored_id(&ask).to_string(), member.clone(), listed(ask))),
                );
            }
        }
        let to = log_end(server, root).await;
        let seen = Self {
            covered,
            idle: active.get(root).is_none(),
            inbox,
            admitted: admitted.clone(),
            messages,
            asks,
        };
        let stood_still = from.is_some() && to == from;
        Ok((seen, stood_still))
    }
}

async fn list(server: &OpenCodeServer, path: &str) -> Result<Vec<Value>, String> {
    match server.get_data(path).await? {
        Value::Array(items) => Ok(items),
        other => Err(format!("OpenCode answered {path} with {other}")),
    }
}

async fn stored_messages(
    server: &OpenCodeServer,
    session: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    let path = format!("/session/{session}/message?limit={limit}&order=desc");
    list(server, &path).await
}

async fn stopped_there(server: &OpenCodeServer, session: &str) {
    if let Some(mut stopped) = server.stop_in_flight(session) {
        let _ = tokio::time::timeout(STOP_WAIT * 2, stopped.wait_for(|done| *done)).await;
    }
}

// WHY: the chat counts a typed `/compact` as a message, and OpenCode keeps it as a compaction.
async fn sent_ids(server: &OpenCodeServer, session: &str) -> Result<Vec<String>, String> {
    let route = format!("/session/{session}/message?limit={REVERT_PAGE}");
    let mut path = format!("{route}&order=asc");
    let mut ids = Vec::new();
    loop {
        let page = server.get_page(&path).await?;
        let messages = page.get("data").and_then(Value::as_array);
        let messages = messages.ok_or_else(|| format!("OpenCode listed no messages at {path}"))?;
        let sent = messages.iter().filter(|message| {
            let is =
                |key: &str, value: &str| message.get(key).and_then(Value::as_str) == Some(value);
            is("type", "user") || (is("type", "compaction") && is("reason", "manual"))
        });
        ids.extend(sent.map(|message| stored_id(message).to_string()));
        match page.pointer("/cursor/next").and_then(Value::as_str) {
            Some(next) if messages.len() == REVERT_PAGE => path = format!("{route}&cursor={next}"),
            _ => return Ok(ids),
        }
    }
}

async fn revert(server: &OpenCodeServer, session: &str, cut: &OwedCut) -> Result<bool, String> {
    let sent = sent_ids(server, session).await?;
    if sent.len() == cut.kept {
        return Ok(true);
    }
    let Some(first) = sent.get(cut.kept).filter(|_| cut.held_messages(sent.len())) else {
        tracing::info!(
            "opencode session {session} holds {} messages, not as the chat had: {:?}; it keeps them",
            sent.len(),
            cut.held
        );
        return Ok(false);
    };
    let route = format!("/session/{session}/revert");
    let answered = |request: reqwest::RequestBuilder| async {
        request
            .timeout(RESYNC_WAIT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map(drop)
            .map_err(|e| e.without_url().to_string())
    };
    let stage = server.request(reqwest::Method::POST, &format!("{route}/stage"));
    let staged = answered(stage.json(&json!({ "messageID": first, "files": false }))).await;
    let reverted = match staged {
        Ok(()) => answered(server.request(reqwest::Method::POST, &format!("{route}/commit"))).await,
        refused => refused,
    };
    if let Err(e) = reverted {
        tracing::warn!("opencode session {session} did not confirm a revert: {e}");
        let _ = answered(server.request(reqwest::Method::DELETE, &route)).await;
    }
    Ok(sent_ids(server, session).await?.len() == cut.kept)
}

async fn log_end(server: &OpenCodeServer, session: &str) -> Option<u64> {
    let path = format!("/experimental/session/{session}/log?after={LOG_END}");
    let answered = async {
        let answer = server
            .request(reqwest::Method::GET, &path)
            .timeout(RESYNC_WAIT)
            .send()
            .await?;
        answer.error_for_status()?.text().await
    };
    let end = answered
        .await
        .inspect_err(|e| tracing::warn!("opencode log of {session} could not be read: {e}"))
        .ok()?;
    end.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data:")?).ok())
        .find(|item| item.get("type").and_then(Value::as_str) == Some("log.synced"))?
        .get("seq")?
        .as_u64()
}

impl AgentDriver for OpenCodeDriver {
    fn rewound(&self) -> bool {
        self.rewound
    }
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
        drop(self.send(text, stage, prompt_name, client_message_id, false));
        Ok(())
    }

    fn waiting(&self) -> Vec<String> {
        (lock(&self.core).turn.undelivered.iter())
            .filter_map(|sent| sent.echo.as_ref().and_then(echoed_id))
            .collect()
    }

    fn stay_stopped(&self) -> CoreResult<()> {
        lock(&self.core).post(Post::StayStopped);
        Ok(())
    }

    fn send_next_step(&self, message: Message<'_>) -> CoreResult<()> {
        self.send_message(message).move_shells();
        Ok(())
    }

    fn send_now(&self, message: Message<'_>) -> CoreResult<()> {
        let mut core = lock(&self.core);
        if core.turn.open || core.turn.executing {
            core.cut();
        }
        drop(core);
        drop(self.send_message(message));
        Ok(())
    }

    fn send_waiting_now(&self) -> CoreResult<()> {
        lock(&self.core).recall();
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
                    .find_map(|sent| match &sent.echo {
                        Some(SessionEvent::UserMessage {
                            client_message_id: Some(cmid),
                            ..
                        }) if cmid == client_message_id => Some(sent.id.clone()),
                        _ => None,
                    })
            };
            let Some(id) = held else {
                return Ok(false);
            };
            let item = {
                let mut core = lock(&self.core);
                if core.turn.returned.remove(&id) {
                    core.take_undelivered(&id);
                    return Ok(true);
                }
                core.turn.withdrawing.insert(id.clone());
                core.inbox_id(&id)
            };
            let deleted = match item {
                Some(item) => {
                    let path = format!("/session/{}/inbox/{item}", self.session_id);
                    (self.server.request(reqwest::Method::DELETE, &path))
                        .timeout(RESYNC_WAIT)
                        .send()
                        .await
                        .and_then(reqwest::Response::error_for_status)
                        .map(drop)
                }
                None => Ok(()),
            };
            // OpenCode answers the delete of a message it already read as a no-op, so only its
            // `inbox.cancelled` says the withdrawal won.
            let deadline = tokio::time::Instant::now() + STOP_WAIT;
            while deleted.is_ok() && tokio::time::Instant::now() < deadline {
                if !lock(&self.core)
                    .turn
                    .undelivered
                    .iter()
                    .any(|sent| sent.id == id)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Ok(lock(&self.core).taken_back(&id))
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

    fn set_permission_mode<'a>(
        &'a self,
        mode: crate::models::PermissionMode,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = CoreResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let Some(build) = &self.permissions_for_mode else {
                return Err(crate::error::CoreError::OutputParse {
                    program: "opencode".into(),
                    detail: "this harness cannot change permission mode without a restart".into(),
                });
            };
            let permissions = build(mode);
            let (tx, rx) = tokio::sync::oneshot::channel();
            let reply = Arc::new(StdMutex::new(Some(tx)));
            let queued = lock(&self.core)
                .posts
                .send(Post::Permissions {
                    mode,
                    permissions,
                    reply,
                })
                .is_ok();
            if !queued {
                let detail = "OpenCode server is no longer running".to_string();
                lock(&self.core).emit(SessionEvent::ProtocolError {
                    detail: detail.clone(),
                    raw: String::new(),
                });
                return Err(crate::error::CoreError::Opencode { detail });
            }
            match rx.await {
                Ok(Ok(())) => {
                    lock(&self.core).permission_mode = Some(mode);
                    Ok(())
                }
                Ok(Err(detail)) => Err(crate::error::CoreError::Opencode { detail }),
                Err(_) => {
                    let detail = "OpenCode server is no longer running".to_string();
                    lock(&self.core).emit(SessionEvent::ProtocolError {
                        detail: detail.clone(),
                        raw: String::new(),
                    });
                    Err(crate::error::CoreError::Opencode { detail })
                }
            }
        })
    }

    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        _message: Option<&str>,
    ) -> CoreResult<()> {
        let mut core = lock(&self.core);
        let owner = match core.take_ask(request_id, allow, None) {
            Some(ask) => ask.owner,
            None => core.root.clone(),
        };
        core.reply_permission(owner, request_id, allow);
        Ok(())
    }

    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> CoreResult<()> {
        let mut core = lock(&self.core);
        let (owner, fields) = match core.take_ask(request_id, true, None) {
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
        let form = match core.asks.get(request_id).map(|ask| &ask.kind) {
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
        let Some(Ask { owner, kind, .. }) = core.take_ask(request_id, allow, Some(by)) else {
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
        Some(lock(&self.core).asks.keys().cloned().collect())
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
