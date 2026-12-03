//! What the validate flow reads of one session: whether it is busy, its user turns and its newest
//! validation report. From the tab's model when this client has it open, else from a read-only
//! tail page folded once and dropped, keeping only the digest.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, Subscription, WeakEntity};
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::LogCursor;
use hyprlayer_proto::WireError;

use super::report::{self, FoundReport};
use super::steps::UserMark;
use crate::connection::Notice;
use crate::features::session::live::{self, Live};
use crate::features::session::model::SessionModel;
use crate::features::session::store::{self, Read};
use crate::services::Services;

const TAIL: u32 = 400;
/// The poll's wait after a failed read, doubled per failure in a row up to `MAX_WAIT`.
const FIRST_WAIT: Duration = Duration::from_secs(3);
const MAX_WAIT: Duration = Duration::from_secs(30);

/// Set by a test: session reads fail before they reach the server, each one counted.
#[cfg(feature = "test-support")]
pub static FAIL_READS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "test-support")]
pub static FAILED_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn refused() -> Option<WireError> {
    #[cfg(feature = "test-support")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        if FAIL_READS.load(Relaxed) {
            FAILED_READS.fetch_add(1, Relaxed);
            return Some(WireError::internal("The test refused the read."));
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct Digest {
    pub working: bool,
    pub users: Vec<UserMark>,
    pub report: Option<FoundReport>,
}

impl Digest {
    fn of(items: &[TranscriptItem], working: bool, after_prompt: bool) -> Self {
        let users = items
            .iter()
            .filter_map(|it| match &it.kind {
                ItemKind::User {
                    created_at,
                    prompt_name,
                    ..
                } => Some(UserMark {
                    created_at: *created_at,
                    prompt_name: prompt_name.clone(),
                }),
                _ => None,
            })
            .collect();
        Self {
            working,
            users,
            report: report::find(items, after_prompt),
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.working == other.working
            && self.users == other.users
            && self.report.as_ref().map(|r| &r.item_id) == other.report.as_ref().map(|r| &r.item_id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Idle,
    InFlight { again: bool },
}

struct Tab {
    model: WeakEntity<SessionModel>,
    /// The item count and busy flag the digest was taken at.
    taken: Option<(usize, bool)>,
    _subscriptions: [Subscription; 2],
}

pub struct SessionRead {
    services: Services,
    id: String,
    after_prompt: bool,
    digest: Option<Digest>,
    /// The log revision and busy flag the last tail read saw, which a probe compares against.
    read_at: Option<(u64, bool)>,
    /// A read landed, or failed: an unknown session is not one still starting.
    tried: bool,
    tab: Option<Tab>,
    fetch: Fetch,
    failures: u32,
    /// Until then the poll's probe stays home; news from the server still reads.
    retry_at: Option<Instant>,
    _subscriptions: Vec<Subscription>,
}

impl SessionRead {
    pub fn new(services: Services, id: String, after_prompt: bool, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_global::<Live>(|this, cx| this.resolve(cx)),
            cx.subscribe(&services.connection, |this, _, notice: &Notice, cx| {
                let ours = match notice {
                    Notice::Connected | Notice::EventsMissed => true,
                    Notice::Runtime(event) => match &**event {
                        RuntimeEvent::SessionLifecycle { session_id, .. }
                        | RuntimeEvent::SessionRevised { session_id, .. } => *session_id == this.id,
                        _ => false,
                    },
                    Notice::Lost => false,
                };
                if ours {
                    this.refresh(cx);
                }
            }),
        ];
        let mut this = Self {
            services,
            id,
            after_prompt,
            digest: None,
            read_at: None,
            tried: false,
            tab: None,
            fetch: Fetch::Idle,
            failures: 0,
            retry_at: None,
            _subscriptions: subscriptions,
        };
        this.resolve(cx);
        if this.tab.is_none() {
            this.refresh(cx);
        }
        this
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn digest(&self) -> Option<&Digest> {
        self.digest.as_ref()
    }

    pub fn tried(&self) -> bool {
        self.tried
    }

    /// A tab's model keeps the digest current itself; only a read without one goes to the server.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.tab.is_some() {
            return;
        }
        if self.fetch != Fetch::Idle {
            self.fetch = Fetch::InFlight { again: true };
            return;
        }
        self.fetch = Fetch::InFlight { again: false };
        let id = self.id.clone();
        self.services.call(
            move |c| async move {
                match refused() {
                    Some(e) => Err(e),
                    None => c.list_session_turns(id, LogCursor::Tail, TAIL).await,
                }
            },
            |this: &mut Self, result, cx| {
                let again = this.fetch == Fetch::InFlight { again: true };
                this.fetch = Fetch::Idle;
                this.tried = true;
                this.back_off(result.is_err(), cx);
                match result {
                    Ok(turns) if this.tab.is_none() => {
                        this.read_at = Some((turns.rev, turns.working));
                        let read = Read {
                            entries: turns.entries,
                            cursor: turns.next_cursor,
                            revs: None,
                            open: None,
                        };
                        let view = store::fold_log(&read, &[], 0, None).view;
                        this.land(
                            Digest::of(&view.items, turns.working, this.after_prompt),
                            cx,
                        );
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("reading session {} failed: {}", this.id, e.message),
                }
                if again {
                    this.refresh(cx);
                }
            },
            cx,
        );
    }

    /// A one-row read that re-reads the tail only when the log or the busy flag moved since.
    pub fn probe(&mut self, cx: &mut Context<Self>) {
        let waiting = (self.retry_at).is_some_and(|at| cx.background_executor().now() < at);
        if self.tab.is_some() || self.fetch != Fetch::Idle || waiting {
            return;
        }
        self.fetch = Fetch::InFlight { again: false };
        let id = self.id.clone();
        self.services.call(
            move |c| async move {
                match refused() {
                    Some(e) => Err(e),
                    None => c.list_session_turns(id, LogCursor::Tail, 1).await,
                }
            },
            |this: &mut Self, result, cx| {
                let again = this.fetch == Fetch::InFlight { again: true };
                this.fetch = Fetch::Idle;
                this.back_off(result.is_err(), cx);
                let moved = match result {
                    Ok(turns) => this.read_at != Some((turns.rev, turns.working)),
                    Err(e) => {
                        log::warn!("probing session {} failed: {}", this.id, e.message);
                        false
                    }
                };
                if again || moved {
                    this.refresh(cx);
                }
            },
            cx,
        );
    }

    fn back_off(&mut self, failed: bool, cx: &Context<Self>) {
        self.failures = if failed { self.failures + 1 } else { 0 };
        self.retry_at = failed.then(|| {
            let wait = FIRST_WAIT * (1 << (self.failures - 1).min(4));
            cx.background_executor().now() + wait.min(MAX_WAIT)
        });
    }

    fn land(&mut self, digest: Digest, cx: &mut Context<Self>) {
        if self.digest.as_ref().is_some_and(|d| d.same(&digest)) {
            return;
        }
        self.digest = Some(digest);
        cx.notify();
    }

    fn resolve(&mut self, cx: &mut Context<Self>) {
        let model = live::get(&self.id, cx);
        let current = self.tab.as_ref().and_then(|t| t.model.upgrade());
        if model.as_ref().map(Entity::entity_id) == current.as_ref().map(Entity::entity_id) {
            return;
        }
        self.tab = model.map(|model| Tab {
            model: model.downgrade(),
            taken: None,
            _subscriptions: [
                cx.observe(&model, |this, _, cx| this.take(cx)),
                cx.observe_release(&model, |this, _, cx| {
                    this.tab = None;
                    this.refresh(cx);
                }),
            ],
        });
        match self.tab {
            Some(_) => self.take(cx),
            None => self.refresh(cx),
        }
    }

    /// Re-scanned only when the item count or the busy flag moves: a streaming reply is never a report.
    fn take(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = &mut self.tab else {
            return;
        };
        let Some(model) = tab.model.upgrade() else {
            return;
        };
        let Some(entry) = model.read(cx).entry() else {
            return;
        };
        let key = (entry.view.items.len(), store::is_busy(&entry.view));
        if tab.taken == Some(key) {
            return;
        }
        tab.taken = Some(key);
        let digest = Digest::of(&entry.view.items, key.1, self.after_prompt);
        self.land(digest, cx);
    }
}
