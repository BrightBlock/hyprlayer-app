//! The transcript: the newest window of rows (`rows::TAIL_ITEMS`, as the web's tail) mounted in
//! one scrolled container, so a selection spans every mounted row (`markdown/tests.rs`). It follows
//! the tail while the user hasn't scrolled up, keeps their row (`place`) through a reflow when they
//! have, and "Show earlier" grows the window by a page.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, Pixels, ScrollHandle, Subscription, Task,
    Window,
};
use hyprlayer_core::Harness;
use hyprlayer_models::GoalCheckOutcome;
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::markdown;
use serde_json::{Value, json};

use super::cards::{GoalCardSlot, ReadyCard};
use super::drawer;
use super::model::SessionModel;
use super::place::Place;
use super::rows::{Body, Built, IncomingLink, Plan, Row, User};
use super::store::{Link, QueuedMessage};
use super::subagents::Spawned;
use super::tools::DiffCache;
use crate::connection::Connection;
use crate::io::Io;

mod cards;
pub(in crate::features::session) mod image_cache;

pub(crate) fn image_cache_dump(cx: &App) -> Value {
    image_cache::ImageCache::dump(cx)
}
mod images;
mod items;
mod letters;
mod render;
mod scroll;
mod sync;
mod widgets;

pub use crate::format::harness_label;
use scroll::Bar;
use sync::{PlanFacts, SyncStamp};
pub use widgets::attachments;
use widgets::strip_text;
pub(super) use widgets::{card_title, q_card};

/// `useCopyFeedback`'s 1200ms.
const COPIED: Duration = Duration::from_millis(1200);

pub enum TranscriptEvent {
    /// A plan card asked for its preview beside the transcript (Decision 4).
    Preview(Plan),
    /// The sign-in card's "Open {harness} settings".
    OpenSettings(Option<Harness>),
    /// An incoming message's link to the session, terminal or agent that sent it.
    OpenSender(String),
}

impl EventEmitter<TranscriptEvent> for Transcript {}

pub struct Transcript {
    model: Entity<SessionModel>,
    ready: Option<Box<dyn ReadyCard>>,
    /// The user item the ready card sits before; `None` puts it last.
    ready_before: Option<String>,
    goal: Option<Box<dyn GoalCardSlot>>,
    /// The user item the goal's card sits before; `None` puts it last, above the ready card.
    goal_before: Option<String>,
    cwd: String,
    store: markdown::Store,
    /// Fingerprints of entries already synced into `store`, so unchanged rows skip escaping.
    synced: HashMap<String, SyncStamp>,
    scroll: ScrollHandle,
    built: Built,
    /// Read scrolled up, the window ends here, so turns landing below don't mount.
    until: Option<String>,
    queued: Vec<QueuedMessage>,
    can_withdraw: bool,
    /// The row index the "new from" line sits above, and the device.
    divider: Option<(usize, String)>,
    /// Another device's turns are held: a placeholder shows where they will land.
    held: bool,
    /// A pull is reading them: the placeholder shimmers.
    syncing: bool,
    stuck: bool,
    last_offset: f32,
    bar: Bar,
    replaced: bool,
    /// Left the bottom at this `local_rev`, with the divider shown then: `newTurns`.
    away: Option<(u64, Option<i64>)>,
    local_rev: u64,
    divider_seq: Option<i64>,
    /// The divider has been in view: leaving through the top now reads it past.
    divider_seen: Rc<Cell<bool>>,
    /// The divider's vertical span relative to scroll offset (`top - y`, `bottom - y`).
    divider_span: Rc<Cell<Option<(Pixels, Pixels)>>>,
    /// `useFreshFromSeq`: rows from the divider on glide in until then.
    fresh_until: Option<Instant>,
    open: HashSet<String>,
    /// Lazily computed `Edit`/`MultiEdit` diffs, keyed by `tool_use_id`.
    diffs: Rc<RefCell<DiffCache>>,
    /// Each user item's time, kept off the rows: the log's and an echo's stamps differ.
    sent_at: HashMap<String, f64>,
    /// The row that should keep its place on screen: after "Show earlier", or after a jump.
    anchor: Option<String>,
    /// The column child to bring to the top on the next prepaint: `scroll_to_top_of_item` only
    /// sees the scroller's own children, and the rows sit in a column inside it.
    anchor_at: Rc<Cell<Option<usize>>>,
    /// Where a scrolled-up reader is, as last painted, for the next reflow.
    place: Rc<RefCell<Option<Place>>>,
    /// The row whose bottom keeps its place when a page drops rows above it, and its column child.
    anchor_end: Option<String>,
    anchor_end_at: Rc<Cell<Option<usize>>>,
    /// Last `SessionModel::structural_rev` observed; unchanged means a stream-only tail update.
    last_structural_rev: u64,
    /// Bumped per full rebuild (`rebuilds` in `dump()`).
    built_at: u64,
    /// Bumped per full rebuild or streaming tail update; `painted` tracks the last drawn one.
    rows_rev: u64,
    painted: u64,
    renders: u64,
    /// A row `scroll_to_tool` brings into view on the next frame.
    jump: Option<String>,
    asked: Option<String>,
    ask_focus: gpui::FocusHandle,
    ask_held: bool,
    /// The user item whose copy button says "Copied", until its timer ends.
    copied: Option<(String, Task<()>)>,
    /// The plan card whose preview is open beside the transcript, by tool use id.
    previewing: Option<String>,
    /// Each plan card's title, phases and mtime: inline plans by tool use id, docs by key once read.
    plan_facts: HashMap<String, PlanFacts>,
    /// Whether each plan card's content box fit its hint last frame, by tool use id.
    plan_wide: Rc<RefCell<HashMap<String, bool>>>,
    images: images::Images,
    connection: Entity<Connection>,
    io: Io,
    /// `None` without a subagent drawer; else the spawned agents it was last built around.
    drawer: Option<Spawned>,
    history: Option<Entity<drawer::History>>,
    letters: letters::LettersSent,
    agent_name: Option<String>,
    _spawns: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

pub(super) const PLAN_ICON: Key = Key::DocText;

impl Transcript {
    pub fn new(
        model: Entity<SessionModel>,
        ready: Option<Box<dyn ReadyCard>>,
        goal: Option<Box<dyn GoalCardSlot>>,
        cwd: String,
        (connection, io): (Entity<Connection>, Io),
        cx: &mut Context<Self>,
    ) -> Self {
        let owner = cx.entity_id();
        let mut subscriptions = vec![
            cx.observe(&model, |this, _, cx| this.on_model(cx)),
            cx.on_release(move |_, cx| image_cache::ImageCache::release_owner(cx, owner)),
        ];
        let weak = cx.weak_entity();
        if let Some(r) = &ready {
            let weak = weak.clone();
            subscriptions.push(r.observe(
                Rc::new(move |cx| {
                    let _ = weak.update(cx, |this, cx| this.place_ready(cx));
                }),
                cx,
            ));
        }
        if let Some(g) = &goal {
            subscriptions.push(g.observe(
                Rc::new(move |cx| {
                    let _ = weak.update(cx, |this, cx| this.place_goal(cx));
                }),
                cx,
            ));
        }
        let last_structural_rev = model.read(cx).structural_rev();
        let scroll = ScrollHandle::new();
        let mut this = Self {
            model,
            ready,
            ready_before: None,
            goal,
            goal_before: None,
            cwd,
            store: markdown::Store::default(),
            synced: HashMap::new(),
            bar: Bar::new(&scroll),
            replaced: false,
            scroll,
            place: Rc::default(),
            anchor_at: Rc::default(),
            built: Built::default(),
            until: None,
            queued: Vec::new(),
            can_withdraw: true,
            divider: None,
            held: false,
            syncing: false,
            stuck: true,
            last_offset: 0.,
            away: None,
            local_rev: 0,
            divider_seq: None,
            divider_seen: Rc::default(),
            divider_span: Rc::default(),
            fresh_until: None,
            open: HashSet::new(),
            diffs: Rc::default(),
            sent_at: HashMap::new(),
            anchor: None,
            anchor_end: None,
            anchor_end_at: Rc::default(),
            last_structural_rev,
            built_at: 0,
            rows_rev: 0,
            painted: 0,
            renders: 0,
            jump: None,
            asked: None,
            ask_focus: cx.focus_handle(),
            ask_held: false,
            copied: None,
            previewing: None,
            drawer: None,
            history: None,
            letters: letters::LettersSent::default(),
            agent_name: None,
            _spawns: Vec::new(),
            plan_facts: HashMap::new(),
            plan_wide: Rc::default(),
            images: images::Images::default(),
            connection,
            io,
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    pub fn set_agent_name(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if self.agent_name != name {
            self.agent_name = name;
            cx.notify();
        }
    }

    /// The plan card whose preview the session view shows.
    pub fn set_previewing(&mut self, tool_use_id: Option<String>, cx: &mut Context<Self>) {
        self.previewing = tool_use_id;
        cx.notify();
    }

    pub fn set_drawer(&mut self, workstream: String, cx: &mut Context<Self>) {
        self.history = drawer::history(workstream, cx);
        let sources = cx
            .try_global::<drawer::Sources>()
            .map(|s| (s.sessions.clone(), s.ptys.clone()));
        self._spawns = sources
            .into_iter()
            .flat_map(|(sessions, ptys)| {
                [
                    cx.observe(&sessions, |this, _, cx| this.follow_spawned(cx)),
                    cx.observe(&ptys, |this, _, cx| this.follow_spawned(cx)),
                ]
            })
            .collect();
        if let Some(history) = self.history.clone() {
            self._spawns
                .push(cx.observe(&history, |this, _, cx| this.follow_spawned(cx)));
        }
        self.drawer = Some(self.spawned(cx));
        self.rebuild(cx);
    }

    fn spawned(&self, cx: &App) -> Spawned {
        let past = (self.history.as_ref())
            .and_then(|h| h.read(cx).last())
            .map_or(&[][..], Vec::as_slice);
        drawer::spawned(self.model.read(cx).id(), past, cx)
    }

    fn follow_spawned(&mut self, cx: &mut Context<Self>) {
        let next = Some(self.spawned(cx));
        if self.drawer.is_some() && self.drawer != next {
            self.drawer = next;
            self.rebuild(cx);
        }
    }

    pub(super) fn copy(&mut self, id: &str, text: &str, cx: &mut Context<Self>) {
        crate::effects::run(
            crate::effects::Effect::Copy {
                text: text.to_string(),
            },
            cx,
        );
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((id.to_string(), timer));
        cx.notify();
    }

    /// The sign-in card's Retry is relaunching the harness.
    pub(super) fn retrying(&self, cx: &App) -> bool {
        self.model
            .read(cx)
            .entry()
            .is_some_and(|e| e.link == Link::Resuming)
    }

    #[cfg(feature = "perf-probe")]
    pub fn perf_scroll(&self) -> ScrollHandle {
        self.scroll.clone()
    }

    pub fn model(&self) -> &Entity<SessionModel> {
        &self.model
    }

    /// The rows the last frame drew; `None` while newer ones wait for a frame.
    pub fn painted_rows(&self) -> Option<&[Row]> {
        (self.painted == self.rows_rev).then_some(self.built.rows.as_slice())
    }

    /// The rendered rows for the drive bridge and the E2E.
    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "ready": self.ready.as_ref().map_or(Value::Null, |r| r.card_json(cx)),
            "readyPhase": self.ready.as_ref().map_or(Value::Null, |r| r.phase_json(cx)),
            "readyHeld": self.ready.as_ref().is_some_and(|r| r.held(cx)),
            "readyBefore": self.ready_before,
            "goalCard": self.goal.as_ref().map_or(Value::Null, |g| g.dump(self.goal_before.as_deref(), cx)),
            "goalStrips": self.strips(cx).iter().map(|(before, it)| json!({
                "n": it.n,
                "text": strip_text(it),
                "before": before,
            })).collect::<Vec<_>>(),
            "rows": self.built.rows.iter().map(|r| {
                let text = match &r.body {
                    Body::GoalIteration { client_message_id, .. } => {
                        self.iteration_label(client_message_id.as_deref(), cx)
                    }
                    _ => r.summary(),
                };
                let mut row = json!({ "kind": r.kind(), "id": r.id, "text": text });
                if r.auth_prompt() {
                    row["auth"] = json!(true);
                    if self.retrying(cx) {
                        row["retrying"] = json!(true);
                    }
                }
                if let Some(running) = r.running() {
                    row["running"] = json!(running);
                }
                match &r.body {
                    Body::Agent { .. } => row["open"] = json!(self.open.contains(&r.id)),
                    Body::GoalIteration { client_message_id, .. } => {
                        row["label"] = json!(self.iteration_label(client_message_id.as_deref(), cx));
                    }
                    Body::Plan(plan) => {
                        row["meta"] = json!(self.plan_meta(plan));
                        row["title"] = json!(self.plan_title(plan));
                        row["icon"] = json!(format!("{PLAN_ICON:?}"));
                        if self.previewing.as_deref() == Some(plan.tool_use_id.as_str()) {
                            row["active"] = json!(true);
                        }
                    }
                    Body::Sent(_) => {
                        row["body"] = json!(self.store.get(&format!("{}#text", r.id)).map(|s| s
                            .read(cx)
                            .rendered_text()
                            .as_str()
                            .trim_end()
                            .to_string()));
                    }
                    Body::User(User { incoming: Some(incoming), .. }) => {
                        row["incoming"] = json!({
                            "kind": incoming.kind,
                            "title": incoming.title,
                            "links": incoming.links.iter().map(IncomingLink::label).collect::<Vec<_>>(),
                            "body": self.store.get(&r.id).map(|s| s.read(cx).rendered_text().as_str().trim_end().to_string()),
                        });
                    }
                    Body::Exit { stderr: Some(stderr), .. } => {
                        row["stderr"] = json!(stderr);
                    }
                    _ => {}
                }
                row
            }).collect::<Vec<_>>(),
            "copied": self.copied.as_ref().map(|(id, _)| id),
            "goalChecks": self.strips(cx).iter().map(|(_, it)| {
                let failed = it.results.iter().any(|r| r.outcome != GoalCheckOutcome::Pass);
                json!({ "n": it.n, "summary": strip_text(it), "failed": failed })
            }).collect::<Vec<_>>(),
            "window": {
                "start": self.built.start,
                "end": self.built.end,
                "topLevel": self.built.top_level,
                "first": self.built.first,
            },
            "following": self.stuck,
            "painted": self.painted == self.rows_rev,
            "rebuilds": self.built_at,
            "renders": self.renders,
            "divider": self.divider.as_ref().map(|(_, device)| device),
            "held": self.held.then(|| json!({ "shimmer": self.syncing })),
            "markdown": markdown::dump(cx),
            "images": self.images.dump(self.model.read(cx).id(), cx),
            "imageRetries": self.images.retries(),
            "imageCache": image_cache::ImageCache::dump(cx),
            "imageLightbox": self.images.lightbox_dump(),
            "imageStrips": self.images.strips_dump(),
        })
    }

    /// The renders so far; a frame that reuses the cached view leaves it be.
    pub fn renders(&self) -> u64 {
        self.renders
    }

    /// The session's goal is looping: its turns end by design, out of view or not.
    pub fn goal_running(&self, cx: &App) -> bool {
        self.goal_source(cx)
            .and_then(|s| s.read(cx).goal(cx))
            .is_some_and(|g| g.status == hyprlayer_models::GoalStatus::Running)
    }

    pub(super) fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.open.remove(id) {
            self.open.insert(id.to_string());
            self.sync_store(cx);
        }
        cx.notify();
    }

    pub(super) fn toggler(
        &self,
        key: String,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.toggle(&key, cx));
        }
    }
}
