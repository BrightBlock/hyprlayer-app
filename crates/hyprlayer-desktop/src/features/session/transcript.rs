//! The transcript: the newest window of rows (`rows::TAIL_ITEMS`, as the web's tail) mounted in
//! one scrolled container, so a selection spans every mounted row (`markdown/tests.rs`). It follows
//! the tail while the user hasn't scrolled up, keeps their row (`place`) through a reflow when they
//! have, and "Show earlier" grows the window by a page.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, img, relative, Animation, AnimationExt as _, AnyElement, App, Bounds, ClickEvent,
    Context, Div, Entity, EventEmitter, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollEvent, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task,
    TextOverflow, WeakEntity, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::hover_card::HoverCard;
use gpui_component::scroll::{Scrollbar, ScrollbarMode, ScrollbarThumbStyle};
use gpui_component::tooltip::Tooltip;
use gpui_component::Sizable as _;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind, ItemKind, ToolResult};
use hyprlayer_core::Harness;
use hyprlayer_models::{Goal, GoalCheckOutcome, GoalIteration, Workstream};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{button, sm, web_button, web_button_state, Look, Scale, Variant};
use hyprlayer_ui::icon::{icon, shimmer, spinner, stream_cursor, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use hyprlayer_ui::{elevation, fonts, markdown};
use serde_json::{json, Value};

use hyprlayer_core::models::session::ExitOutcome;

use super::drawer;
use super::model::SessionModel;
use super::place::Place;
use super::ready::{self, Card, Ready};
use super::rows::{
    self, Ask, Body, Built, Incoming, IncomingKind, IncomingLink, Permission, Plan, Row, Status,
    Tool, User,
};
use super::store::{self, Link, QueuedMessage};
use super::subagents::{self, Left, Spawned};
use super::sync::SyncPhase;
use super::tools::{base_name, DiffCache, DiffKind, DiffLine, EditDiff, Naming};
use crate::connection::Connection;
use crate::effects;
use crate::features::goals::aside::check_ticks;
use crate::features::goals::display::iteration_spend;
use crate::features::goals::session_goal::SessionGoal;
use crate::features::review::handoff::{self, GoalCard};
use crate::features::{changes, review};
use crate::format::elapsed;
use crate::format::relative_time;
use crate::io::Io;
use crate::keymap;
use crate::plan_doc;

/// `RESTICK_PX`: scrolling back within this of the bottom follows the tail again.
const RESTICK: f32 = 24.0;
/// Share of the visible transcript height scrolled per Page Up / Page Down, keeping overlap.
const PAGE_SCROLL_FRACTION: f32 = 0.88;
/// Rows past `TAIL_ITEMS` a followed window takes on before it re-tails.
const FOLLOW_SLACK: usize = 30;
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
    ready: Entity<Ready>,
    /// The user item the ready card sits before; `None` puts it last.
    ready_before: Option<String>,
    goal: Option<Entity<GoalCard>>,
    /// The user item the goal's card sits before; `None` puts it last, above the ready card.
    goal_before: Option<String>,
    cwd: String,
    store: markdown::Store,
    /// Fingerprints of entries already synced into `store`, so unchanged rows skip escaping.
    synced: HashMap<String, SyncStamp>,
    #[cfg(test)]
    store_syncs: usize,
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
    /// Last frame's scroll offset: a move up from any source (wheel, scrollbar, keys) lets go.
    last_offset: f32,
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
    /// The user item whose copy button says "Copied", until its timer ends.
    copied: Option<(String, Task<()>)>,
    /// The plan card whose preview is open beside the transcript, by tool use id.
    previewing: Option<String>,
    /// Each plan card's title, phases and mtime: inline plans by tool use id, docs by key once read.
    plan_facts: HashMap<String, PlanFacts>,
    /// Whether each plan card's content box fit its hint last frame, by tool use id.
    plan_wide: Rc<RefCell<HashMap<String, bool>>>,
    connection: Entity<Connection>,
    io: Io,
    /// `None` without a subagent drawer; else the spawned agents it was last built around.
    drawer: Option<Spawned>,
    history: Option<Entity<drawer::History>>,
    _spawns: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

const PLAN_ICON: Key = Key::DocText;

enum Follow {
    Page,
    Restuck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SyncKind {
    Raw,
    Plain,
    KeepBreaks,
    ToolInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyncStamp {
    kind: SyncKind,
    len: usize,
    hash: u64,
}

impl SyncStamp {
    fn of(kind: SyncKind, source: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        Self {
            kind,
            len: source.len(),
            hash: hasher.finish(),
        }
    }

    fn of_tool(harness: Option<Harness>, name: &str, input: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        harness.map(Harness::as_str).hash(&mut hasher);
        name.hash(&mut hasher);
        input.hash(&mut hasher);
        Self {
            kind: SyncKind::ToolInput,
            len: input.len(),
            hash: hasher.finish(),
        }
    }
}

fn output_text(result: &ToolResult) -> &str {
    if !result.content.is_empty() {
        result.content.as_str()
    } else if result.is_error {
        "(error, no output)"
    } else {
        "(no output)"
    }
}

#[derive(Clone, Debug, Default)]
struct PlanFacts {
    title: Option<String>,
    phases: usize,
    mtime: Option<f64>,
}

pub fn harness_label(harness: Option<Harness>) -> &'static str {
    match harness {
        Some(Harness::Codex) => "Codex",
        Some(Harness::Opencode) => "OpenCode",
        Some(Harness::Claude) => "Claude Code",
        None => "The agent",
    }
}

impl Transcript {
    pub fn new(
        model: Entity<SessionModel>,
        ready: Entity<Ready>,
        goal: Option<Entity<GoalCard>>,
        cwd: String,
        (connection, io): (Entity<Connection>, Io),
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.observe(&model, |this, _, cx| this.on_model(cx)),
            cx.observe(&ready, |this, _, cx| this.place_ready(cx)),
        ];
        subscriptions.extend(
            goal.as_ref()
                .map(|g| cx.observe(g, |this, _, cx| this.place_goal(cx))),
        );
        let last_structural_rev = model.read(cx).structural_rev();
        let mut this = Self {
            model,
            ready,
            ready_before: None,
            goal,
            goal_before: None,
            cwd,
            store: markdown::Store::default(),
            synced: HashMap::new(),
            #[cfg(test)]
            store_syncs: 0,
            scroll: ScrollHandle::new(),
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
            copied: None,
            previewing: None,
            drawer: None,
            history: None,
            _spawns: Vec::new(),
            plan_facts: HashMap::new(),
            plan_wide: Rc::default(),
            connection,
            io,
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            self.built = Built::default();
            cx.notify();
            return;
        };
        let lines = self
            .drawer
            .as_ref()
            .map(|spawned| subagents::lines(entry, spawned));
        let ctx = rows::Ctx {
            self_id: Some(model.self_id()),
            // `busy={working}`: a pending ask stops the spinners.
            busy: store::is_working(&entry.view),
            naming: Naming {
                harness: entry.harness,
                mcp_servers: &entry.view.mcp_servers,
                cwd: Some(&self.cwd),
            },
            harness_label: harness_label(entry.harness),
            auth_open: store::open_auth_prompt(&entry.view),
            compacting: entry.view.compacting,
            agents: lines.as_ref(),
        };
        let built = rows::build(
            &entry.view.items,
            self.built.first.as_deref(),
            self.until.as_deref(),
            ctx,
        );
        if self.until != built.last {
            self.until = None;
        }
        self.divider = entry.divider.as_ref().and_then(|d| {
            rows::divider_at(&built.rows, &entry.view.items, d.seq).map(|at| (at, d.device.clone()))
        });
        self.held = entry.sync.as_ref().is_some_and(|s| {
            s.phase != SyncPhase::InSync
                && s.working_device.is_none()
                && (s.remote_rev > s.local_rev || !s.pending_turns.is_empty())
        });
        self.syncing = entry
            .sync
            .as_ref()
            .is_some_and(|s| s.phase == SyncPhase::Syncing);
        self.sent_at = entry
            .view
            .items
            .iter()
            .filter_map(|it| match &it.kind {
                ItemKind::User {
                    created_at: Some(at),
                    ..
                } => Some((it.id.clone(), *at)),
                _ => None,
            })
            .collect();
        self.local_rev = entry.sync.as_ref().map_or(0, |s| s.local_rev);
        let divider_seq = entry.divider.as_ref().map(|d| d.seq);
        if divider_seq != self.divider_seq {
            self.divider_seen.set(false);
            self.divider_span.set(None);
            self.fresh_until = divider_seq.map(|_| Instant::now() + FRESH);
        }
        self.divider_seq = divider_seq;
        self.queued = entry.queued.clone();
        self.can_withdraw = entry.harness != Some(Harness::Codex);
        let mounted = rows::mounted_ids(&built.rows);
        let queued_len = self.queued.len();
        let keep = |key: &str| {
            let owner = key.split('#').next().unwrap_or(key);
            if owner == "queued" {
                key.strip_prefix("queued#")
                    .and_then(|i| i.parse::<usize>().ok())
                    .is_some_and(|i| i < queued_len)
            } else {
                mounted.contains(owner)
            }
        };
        self.store.retain(keep);
        self.synced.retain(|key, _| keep(key));
        let mounted_tools = rows::mounted_tool_use_ids(&built.rows);
        self.diffs
            .borrow_mut()
            .retain(|id| mounted_tools.contains(id));
        self.built = built;
        self.built_at += 1;
        self.rows_rev += 1;
        self.sync_store(cx);
        self.read_plans(cx);
        self.place_ready(cx);
        self.place_goal(cx);
    }

    fn sync_entry(
        &mut self,
        key: &str,
        stamp: SyncStamp,
        build: impl FnOnce() -> Cow<'static, str>,
        cx: &mut App,
    ) {
        if self.synced.get(key) == Some(&stamp) && self.store.get(key).is_some() {
            return;
        }
        let text = build();
        self.store.sync(key, text.as_ref(), cx);
        self.synced.insert(key.to_string(), stamp);
        #[cfg(test)]
        {
            self.store_syncs += 1;
        }
    }

    fn sync_raw(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::Raw, text);
        if self.synced.get(key) == Some(&stamp) && self.store.get(key).is_some() {
            return;
        }
        self.store.sync(key, text, cx);
        self.synced.insert(key.to_string(), stamp);
        #[cfg(test)]
        {
            self.store_syncs += 1;
        }
    }

    fn sync_plain(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::Plain, text);
        self.sync_entry(key, stamp, || Cow::Owned(markdown::plain(text)), cx);
    }

    fn sync_keep_breaks(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::KeepBreaks, text);
        self.sync_entry(key, stamp, || Cow::Owned(markdown::keep_breaks(text)), cx);
    }

    /// Populates `self.store` for every visible mounted row and queued chip, skipping collapsed
    /// sections and unchanged rows.
    fn sync_store(&mut self, cx: &mut Context<Self>) {
        let (harness, mcp_servers) = match self.model.read(cx).entry() {
            Some(entry) => (entry.harness, entry.view.mcp_servers.clone()),
            None => (None, Vec::new()),
        };
        let cwd = self.cwd.clone();
        let naming = Naming {
            harness,
            mcp_servers: &mcp_servers,
            cwd: Some(&cwd),
        };
        let rows = std::mem::take(&mut self.built.rows);
        for row in &rows {
            self.sync_row(row, naming, cx);
        }
        self.built.rows = rows;
        let queued = std::mem::take(&mut self.queued);
        for (index, message) in queued.iter().enumerate() {
            let text = message
                .prompt_name
                .as_deref()
                .unwrap_or(message.text.as_str());
            self.sync_plain(&format!("queued#{index}"), text, cx);
        }
        self.queued = queued;
    }

    fn sync_row(&mut self, row: &Row, naming: Naming<'_>, cx: &mut App) {
        let id = row.id.as_str();
        match &row.body {
            Body::User(user) if !user.text.is_empty() => {
                if let Some(incoming) = &user.incoming {
                    if !incoming.body.is_empty() {
                        self.sync_keep_breaks(id, &incoming.body, cx);
                    }
                } else if let (Some(review), Some(_)) = (&user.review, &user.prompt) {
                    if let Some(summary) = &review.summary {
                        self.sync_plain(&format!("{id}#summary"), summary, cx);
                    }
                } else if user.prompt.is_some() {
                    if self.open.contains(&format!("{id}#prompt")) {
                        self.sync_plain(&format!("{id}#body"), &user.text, cx);
                    }
                } else {
                    self.sync_plain(id, &user.text, cx);
                }
            }
            Body::GoalIteration { text, .. } => {
                if self.open.contains(&format!("{id}#goal")) {
                    self.sync_plain(id, text, cx);
                }
            }
            Body::Assistant {
                text, streaming, ..
            } => {
                if !streaming || !text.is_empty() {
                    self.sync_raw(id, text, cx);
                }
            }
            Body::Thinking { text } => {
                if self.open.contains(id) {
                    self.sync_plain(&format!("{id}#text"), text, cx);
                }
            }
            Body::Skill {
                body: Some(body), ..
            } => {
                if self.open.contains(id) {
                    self.sync_raw(&format!("{id}#skill"), body, cx);
                }
            }
            Body::Tool(tool) => {
                if self.open.contains(id) {
                    if !tool.input.is_empty() {
                        let stamp = SyncStamp::of_tool(naming.harness, &tool.name, &tool.input);
                        self.sync_entry(
                            &format!("{id}#input"),
                            stamp,
                            || Cow::Owned(markdown::plain(&tool.pretty_input(naming))),
                            cx,
                        );
                    }
                    if let Some(skill) = &tool.skill_body {
                        self.sync_raw(&format!("{id}#skill"), skill, cx);
                    }
                    if let Some(result) = &tool.result {
                        self.sync_plain(&format!("{id}#result"), output_text(result), cx);
                    }
                }
            }
            Body::Group { members, .. } => {
                if self.open.contains(id) {
                    for member in members {
                        self.sync_row(member, naming, cx);
                    }
                }
            }
            Body::Subagent { tool, children, .. } | Body::Agent { tool, children, .. } => {
                if self.open.contains(id) {
                    for child in children {
                        self.sync_row(child, naming, cx);
                    }
                    if let Some(result) = &tool.result {
                        self.sync_plain(&format!("{id}#result"), output_text(result), cx);
                    }
                }
            }
            Body::Error { raw, .. } => {
                if self.open.contains(id) {
                    self.sync_plain(&format!("{id}#raw"), raw, cx);
                }
            }
            Body::Compact {
                summary: Some(summary),
                ..
            } => {
                if self.open.contains(id) {
                    self.sync_raw(&format!("{id}#summary"), summary, cx);
                }
            }
            Body::Exit {
                bad: true,
                remedy: None,
                stderr: Some(stderr),
                ..
            } => {
                self.sync_plain(&format!("{id}#stderr"), stderr, cx);
            }
            _ => {}
        }
    }

    /// Streaming fast path for a `PartialText`-only batch: updates just the tail assistant row
    /// and its `TextViewState`, skipping `rows::build`, `subagents::lines`, `read_plans`,
    /// `place_ready` and `place_goal`.
    fn try_stream_tail(&mut self, cx: &mut Context<Self>) -> bool {
        let (id, text) = {
            let model = self.model.read(cx);
            let Some(entry) = model.entry() else {
                return false;
            };
            let Some(idx) = entry.view.open_assistant_index() else {
                return false;
            };
            let Some(item) = entry.view.items.get(idx) else {
                return false;
            };
            let ItemKind::Assistant { text, .. } = &item.kind else {
                return false;
            };
            (item.id.clone(), text.clone())
        };
        let Some(last) = self.built.rows.last_mut() else {
            return self.built.hidden();
        };
        if last.id != id {
            return self.built.hidden();
        }
        let Body::Assistant {
            text: row_text,
            streaming: true,
            ..
        } = &mut last.body
        else {
            return false;
        };
        *row_text = text.clone();
        self.sync_raw(&id, &text, cx);
        self.rows_rev += 1;
        cx.notify();
        true
    }

    /// `goalEndAnchor`.
    fn place_goal(&mut self, cx: &mut Context<Self>) {
        let entry = self.model.read(cx).entry();
        let goal = self.goal.as_ref().and_then(|g| g.read(cx).shown(cx));
        self.goal_before = entry
            .zip(goal)
            .and_then(|(entry, goal)| handoff::anchor(goal, &entry.view.items));
        cx.notify();
    }

    // Only with a card to place: the anchor reads every edit's input.
    fn place_ready(&mut self, cx: &mut Context<Self>) {
        let entry = self.model.read(cx).entry();
        self.ready_before = match (entry, self.ready.read(cx).shows(cx)) {
            (Some(entry), true) => {
                let busy = store::is_busy(&entry.view);
                ready::anchor(&entry.view.items, busy, &self.cwd).map(str::to_string)
            }
            _ => None,
        };
        cx.notify();
    }

    /// `usePlan`'s phases and mtime for each card: an inline plan parsed once, a doc read once.
    fn read_plans(&mut self, cx: &mut Context<Self>) {
        let plans: Vec<Plan> = (self.built.rows.iter())
            .filter_map(|r| match &r.body {
                Body::Plan(plan) => Some(plan.clone()),
                _ => None,
            })
            .collect();
        for plan in plans {
            let inline = plan.key == rows::INLINE_PLAN_KEY;
            let key = if inline {
                plan.tool_use_id.clone()
            } else {
                plan.key.clone()
            };
            if self.plan_facts.contains_key(&key) {
                continue;
            }
            let doc = plan.text.as_deref().map(|text| plan_doc::parse(text, ""));
            let facts = PlanFacts {
                phases: doc.as_ref().map_or(0, |d| d.phases.len()),
                title: doc.map(|d| d.title),
                mtime: None,
            };
            self.plan_facts.insert(key.clone(), facts);
            if !inline {
                self.read_plan(key, cx);
            }
        }
    }

    fn read_plan(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let path = key.clone();
        let doc = self.io.spawn(async move { client.get_doc(path).await });
        cx.spawn(async move |this, cx| {
            let doc = doc
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let Ok(doc) = doc else {
                return;
            };
            let parsed = plan_doc::parse(&doc.content, &key);
            let facts = PlanFacts {
                phases: parsed.phases.len(),
                title: Some(parsed.title),
                mtime: Some(doc.mtime_ms),
            };
            let _ = this.update(cx, |this, cx| {
                this.plan_facts.insert(key, facts);
                cx.notify();
            });
        })
        .detach();
    }

    fn plan_facts(&self, plan: &Plan) -> Option<&PlanFacts> {
        let key = match plan.key == rows::INLINE_PLAN_KEY {
            true => &plan.tool_use_id,
            false => &plan.key,
        };
        self.plan_facts.get(key)
    }

    /// `PlanCard`'s title: the doc's own, once read.
    fn plan_title(&self, plan: &Plan) -> String {
        self.plan_facts(plan)
            .and_then(|f| f.title.clone())
            .unwrap_or_else(|| plan.title.clone())
    }

    /// `PlanCard`'s meta line.
    fn plan_meta(&self, plan: &Plan) -> String {
        if plan.superseded {
            return "Plan · superseded".into();
        }
        let facts = self.plan_facts(plan).cloned().unwrap_or_default();
        let phases = (facts.phases > 0).then(|| match facts.phases {
            1 => "1 phase".to_string(),
            n => format!("{n} phases"),
        });
        std::iter::once("Plan".to_string())
            .chain(phases)
            .chain(facts.mtime.map(relative_time))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The plan card whose preview the session view shows.
    pub fn set_previewing(&mut self, tool_use_id: Option<String>, cx: &mut Context<Self>) {
        self.previewing = tool_use_id;
        cx.notify();
    }

    /// `scrollToTool`: shows the row holding a tool call, mounting older rows and opening its
    /// group first; the next frame centres it.
    pub fn scroll_to_tool(&mut self, tool: &str, cx: &mut Context<Self>) {
        let item = (self.model.read(cx).entry())
            .and_then(|e| rows::top_level_of(&e.view.items, tool))
            .map(|it| it.id.clone());
        if let Some(item) = item {
            self.scroll_to_item(&item, cx);
        }
    }

    /// The composer's drawer owns this session's subagents; `workstream` is `None` for the Lead,
    /// whose composer has none.
    pub fn set_drawer(&mut self, workstream: Option<String>, cx: &mut Context<Self>) {
        let drawer = workstream.is_some();
        self.history = workstream.and_then(|ws| drawer::history(ws, cx));
        let history = self.history.clone();
        let sources = drawer
            .then(|| cx.try_global::<drawer::Sources>())
            .flatten()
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
        if let Some(history) = history {
            self._spawns
                .push(cx.observe(&history, |this, _, cx| this.follow_spawned(cx)));
        }
        self.drawer = drawer.then(|| self.spawned(cx));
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

    /// `scroll_to_tool` by a top-level item's id, as a permission card has.
    pub fn scroll_to_item(&mut self, item: &str, cx: &mut Context<Self>) {
        let item = item.to_string();
        let shown = {
            let Some(entry) = self.model.read(cx).entry() else {
                return;
            };
            (entry.view.items.iter())
                .filter(|it| rows::is_top_level(it))
                .position(|it| it.id == item)
                .map(|at| at >= self.built.start && at < self.built.end)
        };
        let Some(shown) = shown else {
            return;
        };
        if !shown {
            self.built.first = Some(item.clone());
            self.until = None;
            self.rebuild(cx);
        }
        let Some(row) = (self.built.rows.iter())
            .find(|r| rows::mounted_ids(std::slice::from_ref(r)).contains(&item))
        else {
            return;
        };
        let opened = matches!(row.body, Body::Group { .. }) && self.open.insert(row.id.clone());
        self.jump = Some(row.id.clone());
        self.stuck = false;
        self.away = Some((self.local_rev, self.divider_seq));
        if opened {
            self.sync_store(cx);
        }
        cx.notify();
    }

    fn copy(&mut self, id: &str, text: &str, cx: &mut Context<Self>) {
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
    fn retrying(&self, cx: &App) -> bool {
        self.model
            .read(cx)
            .entry()
            .is_some_and(|e| e.link == Link::Resuming)
    }

    #[cfg(feature = "perf-probe")]
    pub fn perf_scroll(&self) -> ScrollHandle {
        self.scroll.clone()
    }

    /// Follows the tail again, as a send or Ctrl+End does.
    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.stuck = true;
        self.away = None;
        self.clear_scroll_targets();
        self.last_offset = f32::from(self.scroll.offset().y);
        if self.until.take().is_some() {
            self.built.first = None;
            self.divider_span.set(None);
            self.rebuild(cx);
        } else {
            self.restuck(cx);
        }
        cx.notify();
    }

    /// Jumps to the very top of the transcript, paging in the first window of history if needed.
    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        let changed_window = if self.built.start > 0 {
            let window = self.model.read(cx).entry().and_then(|entry| {
                let top: Vec<&str> = entry
                    .view
                    .items
                    .iter()
                    .filter(|it| rows::is_top_level(it))
                    .map(|it| it.id.as_str())
                    .collect();
                let first = (*top.first()?).to_string();
                let until =
                    (top.len() > rows::TAIL_ITEMS).then(|| top[rows::TAIL_ITEMS - 1].to_string());
                Some((first, until))
            });
            if let Some((first, until)) = window {
                self.built.first = Some(first);
                self.until = until;
                self.divider_span.set(None);
                self.rebuild(cx);
                true
            } else {
                false
            }
        } else {
            false
        };
        let offset = self.scroll.offset();
        self.clear_scroll_targets();
        self.place.take();
        self.scroll.set_offset(gpui::point(offset.x, gpui::px(0.)));
        self.last_offset = 0.;
        if changed_window || self.built.hidden() || f32::from(self.scroll.max_offset().y) > 2. {
            self.stuck = false;
            self.away.get_or_insert((self.local_rev, self.divider_seq));
        }
        if !changed_window {
            self.check_divider_on_scroll(cx);
        }
        cx.notify();
    }

    /// Scrolls up by one viewport (with a line or two of overlap) and unpins follow mode.
    pub fn scroll_page_up(&mut self, cx: &mut Context<Self>) {
        let height = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        let offset = self.scroll.offset();
        let current = f32::from(offset.y);
        let step = (height * PAGE_SCROLL_FRACTION).max(0.);
        let next = (current + step).min(0.);
        if next <= current {
            return;
        }
        self.clear_scroll_targets();
        self.scroll
            .set_offset(gpui::point(offset.x, gpui::px(next)));
        self.last_offset = next;
        if self.stuck && (max + next) > 2. {
            self.stuck = false;
            self.away.get_or_insert((self.local_rev, self.divider_seq));
        }
        self.check_divider_on_scroll(cx);
        cx.notify();
    }

    /// Scrolls down by one viewport (with overlap); reaching the foot pages down or re-pins follow.
    pub fn scroll_page_down(&mut self, cx: &mut Context<Self>) {
        let height = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        let offset = self.scroll.offset();
        let current = f32::from(offset.y);
        let step = (height * PAGE_SCROLL_FRACTION).max(0.);
        let next = (current - step).max(-max);
        let gap = max + next;
        let moved = next < current;
        if moved {
            self.clear_scroll_targets();
            self.scroll
                .set_offset(gpui::point(offset.x, gpui::px(next)));
            self.last_offset = next;
            self.check_divider_on_scroll(cx);
        }
        let mut changed = moved;
        if !self.stuck && gap < RESTICK {
            if self.built.hidden() {
                self.page_down(cx);
                return;
            }
            self.stuck = true;
            self.away = None;
            self.until = None;
            self.restuck(cx);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn clear_scroll_targets(&mut self) {
        self.anchor = None;
        self.anchor_at.set(None);
        self.anchor_end = None;
        self.anchor_end_at.set(None);
        self.jump = None;
    }

    #[cfg(test)]
    pub(crate) fn scroll_state_for_test(&self) -> (f32, f32, f32, bool, usize, usize, usize) {
        (
            f32::from(self.scroll.offset().y),
            f32::from(self.scroll.max_offset().y),
            f32::from(self.scroll.bounds().size.height),
            self.stuck,
            self.built.start,
            self.built.end,
            self.built.top_level,
        )
    }

    #[cfg(test)]
    pub(crate) fn rebuilds_for_test(&self) -> u64 {
        self.built_at
    }

    pub fn model(&self) -> &Entity<SessionModel> {
        &self.model
    }

    /// `newTurns`: another device's turns that landed since the user scrolled away.
    fn new_turns(&self) -> u64 {
        self.away
            .filter(|(_, divider)| self.divider_seq.is_some() && self.divider_seq != *divider)
            .map_or(0, |(rev, _)| self.local_rev.saturating_sub(rev))
    }

    /// Rebuilds from the model while keeping the mounted window bounded even when a whole turn
    /// lands in one batch. A `PartialText`-only update patches the tail row in place.
    fn on_model(&mut self, cx: &mut Context<Self>) {
        let structural = self.model.read(cx).structural_rev();
        if structural == self.last_structural_rev && self.try_stream_tail(cx) {
            return;
        }
        self.last_structural_rev = structural;
        let prev_last = self.built.last.clone();
        self.retail(prev_last.clone());
        self.rebuild(cx);
        if self.retail(prev_last) {
            self.rebuild(cx);
        }
    }

    /// Keeps the window bounded as turns land: following, rows scrolled off the top drop; scrolled
    /// up, the window's end holds at `hold_at`, so nothing the reader sees moves.
    fn retail(&mut self, hold_at: Option<String>) -> bool {
        let gap = f32::from(self.scroll.max_offset().y + self.scroll.offset().y);
        let over = self.built.rows.len() > rows::TAIL_ITEMS + FOLLOW_SLACK;
        if self.stuck && gap <= 2. && over {
            self.trim_top();
            true
        } else if !self.stuck && over && self.until.is_none() && hold_at.is_some() {
            self.until = hold_at;
            true
        } else {
            false
        }
    }

    /// Whole rows, so a folded run keeps its id and count.
    fn trim_top(&mut self) {
        let rows = &self.built.rows;
        self.built.first = (rows.len().checked_sub(rows::TAIL_ITEMS))
            .and_then(|at| rows.get(at))
            .map(|r| r.id.clone())
            .or(self.built.first.take());
    }

    /// The reader reached the held end: the next page mounts below, and rows above it drop with
    /// the old last row kept where it was.
    fn page_down(&mut self, cx: &mut Context<Self>) {
        let kept = self.built.rows.last().map(|r| r.id.clone());
        self.until = self.built.next_page.clone();
        self.rebuild(cx);
        let rows = &self.built.rows;
        let at = (rows.iter()).position(|r| Some(&r.id) == kept.as_ref());
        // A screen's worth above the kept row stays, whatever the page added below it.
        let from = (rows.len().checked_sub(rows::TAIL_ITEMS))
            .zip(at)
            .map(|(tail, at)| tail.min(at.saturating_sub(rows::TAIL_ITEMS / 2)))
            .filter(|from| *from > 0);
        if let Some(from) = from {
            self.built.first = rows.get(from).map(|r| r.id.clone());
            self.rebuild(cx);
        }
        self.anchor_end = kept;
        cx.notify();
    }

    /// Back at the bottom by scrolling: the window re-tails without waiting for the next delta.
    fn restuck(&mut self, cx: &mut Context<Self>) {
        if self.built.rows.len() > rows::TAIL_ITEMS + FOLLOW_SLACK {
            self.trim_top();
            self.rebuild(cx);
        }
    }

    /// `on_scroll`: notifies only when stuck, away, pagination or divider visibility transitions.
    fn on_scroll(&mut self, _: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let before = (self.stuck, self.away);
        let follow = self.follow();
        match follow {
            Some(Follow::Page) => self.page_down(cx),
            Some(Follow::Restuck) => self.restuck(cx),
            None => {}
        }
        let divider_changed = self.check_divider_on_scroll(cx);
        if follow.is_some() || divider_changed || (self.stuck, self.away) != before {
            cx.notify();
        }
    }

    fn check_divider_on_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        if self.divider.is_none() {
            return false;
        }
        let Some((rel_top, rel_bottom)) = self.divider_span.get() else {
            return false;
        };
        let y = self.scroll.offset().y;
        let view = self.scroll.bounds();
        let bounds = Bounds {
            origin: gpui::point(view.origin.x, rel_top + y),
            size: gpui::size(view.size.width, rel_bottom - rel_top),
        };
        let was_seen = self.divider_seen.get();
        let passed = read_past(Some(&bounds), view, &self.divider_seen);
        if passed {
            self.model.update(cx, |m, cx| m.clear_divider(cx));
            return true;
        }
        self.divider_seen.get() != was_seen
    }

    /// `onScroll`: up more than 1px with a gap over 2px lets go; back within `RESTICK` follows,
    /// or pages down while turns are held below.
    fn follow(&mut self) -> Option<Follow> {
        let (offset, max) = (self.scroll.offset().y, self.scroll.max_offset().y);
        let (offset, gap) = (f32::from(offset), f32::from(max + offset));
        let moved = offset - self.last_offset;
        self.last_offset = offset;
        if self.stuck && moved > 1. && gap > 2. {
            self.stuck = false;
            self.away = Some((self.local_rev, self.divider_seq));
            None
        } else if !self.stuck && moved < 0. && gap < RESTICK {
            if self.built.hidden() {
                return Some(Follow::Page);
            }
            self.stuck = true;
            self.away = None;
            self.until = None;
            Some(Follow::Restuck)
        } else {
            None
        }
    }

    /// The rows the last frame drew; `None` while newer ones wait for a frame.
    pub fn painted_rows(&self) -> Option<&[Row]> {
        (self.painted == self.rows_rev).then_some(self.built.rows.as_slice())
    }

    /// The rendered rows for the drive bridge and the E2E.
    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "ready": self.ready.read(cx).card(cx),
            "readyPhase": self.ready.read(cx).phase(cx),
            "readyHeld": self.ready.read(cx).held(cx),
            "readyBefore": self.ready_before,
            "goalCard": self.goal.as_ref().map_or(Value::Null, |g| g.read(cx).dump(self.goal_before.as_deref(), cx)),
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
                    Body::User(User { incoming: Some(incoming), .. }) => {
                        row["incoming"] = json!({
                            "kind": incoming.kind,
                            "links": incoming.links.iter().map(IncomingLink::label).collect::<Vec<_>>(),
                            "body": self.store.get(&r.id).map(|s| s.read(cx).rendered_text().as_str().trim_end().to_string()),
                        });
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
        })
    }

    /// The renders so far; a frame that reuses the cached view leaves it be.
    pub fn renders(&self) -> u64 {
        self.renders
    }

    /// The session's goal is looping: its turns end by design, out of view or not.
    pub fn goal_running(&self, cx: &App) -> bool {
        self.goal.as_ref().is_some_and(|g| g.read(cx).running(cx))
    }

    fn show_earlier(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            return;
        };
        let top: Vec<&str> = entry
            .view
            .items
            .iter()
            .filter(|it| rows::is_top_level(it))
            .map(|it| it.id.as_str())
            .collect();
        let start = self.built.start.saturating_sub(rows::EARLIER_ITEMS);
        self.anchor = self.built.rows.first().map(|r| r.id.clone());
        self.built.first = top.get(start).map(|id| id.to_string());
        self.stuck = false;
        self.away = Some((self.local_rev, self.divider_seq));
        self.rebuild(cx);
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.open.remove(id) {
            self.open.insert(id.to_string());
            self.sync_store(cx);
        }
        cx.notify();
    }

    fn toggler(
        &self,
        key: String,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.toggle(&key, cx));
        }
    }

    fn md(&self, key: &str, text: &str, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        // A column, so the view's pull-up shortens the row instead of collapsing through it.
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(markdown::view(state, cx).mt(-markdown::lead(text)))
            .into_any_element()
    }

    /// An agent's report or a notice: Markdown at the bubble's size, its line breaks kept.
    fn report(&self, key: &str, text: &str, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(markdown::view_typed(state, Type::Body, cx).mt(-markdown::lead(text)))
            .into_any_element()
    }

    /// Plain text in the transcript's one selection, at `ty` (Tauri's `whitespace-pre-wrap` runs).
    fn plain(&self, key: &str, ty: Type, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .min_w_0()
            .child(markdown::view(state, cx).typed(ty))
            .into_any_element()
    }

    /// `<pre>` boxes: tool input and output, stderr, raw errors.
    fn pre(&self, key: &str, max_h: f32, bad: bool, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let (bg, ink) = if bad {
            (t.bad.opacity(0.1), t.bad)
        } else {
            (t.surface.opacity(0.6), t.ink_dim)
        };
        div()
            .id(SharedString::from(format!("{key}#pre")))
            .max_h(zpx(max_h))
            .overflow_y_scroll()
            .rounded(zpx(4.))
            .bg(bg)
            .p(zpx(8.))
            .font_family(fonts::MONO)
            .text_color(ink)
            .child(
                markdown::view(state, cx)
                    .typed(Type::Meta)
                    .font_family(fonts::MONO),
            )
            .into_any_element()
    }

    /// The kind-to-renderer table.
    fn row(&mut self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id.as_str();
        match &row.body {
            Body::User(user) => self.user(id, user, cx),
            Body::GoalIteration {
                client_message_id, ..
            } => self.goal_iteration(id, client_message_id.as_deref(), cx),
            Body::Assistant {
                text,
                streaming,
                auth_prompt,
            } => {
                let text = self.assistant(id, text, *streaming, cx);
                if !auth_prompt {
                    return text;
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.))
                    .child(text)
                    .child(self.auth_card(id, cx))
                    .into_any_element()
            }
            Body::Thinking { .. } => self.thinking(id, cx),
            Body::Skill { name, body, .. } => self.skill(id, name, body.as_deref(), cx),
            Body::Tool(tool) => self.tool(id, tool, cx),
            Body::Group { .. } => self.group(id, &row.body, cx),
            Body::Subagent {
                tool,
                tools,
                running,
                children,
            } => self.subagent(id, tool, *tools, *running, children, cx),
            Body::Agent {
                left,
                tool,
                children,
            } => self.agent_line(id, left, tool, children, cx),
            Body::Plan(plan) => self.plan(plan, cx),
            Body::Permission(permission) => self.permission(permission, cx),
            Body::Error { detail, .. } => self.error(id, detail, cx),
            Body::Compact { label, summary } => self.compact(id, label, summary.as_deref(), cx),
            Body::Divider { label } => {
                let t = tokens(cx);
                boundary(label, t.ink_dim.opacity(0.7), t.edge, cx)
            }
            Body::QueuedCommand { label, detail } => {
                let t = tokens(cx);
                step_static(cx)
                    .typed(Type::Ui)
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(zpx(8.))
                            .rounded_full()
                            .bg(t.accent),
                    )
                    .child(icon(Key::Retry, Size::Xs).text_color(t.ink_dim))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(fonts::mono().family)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(label.clone()),
                    )
                    .when_some(detail.clone(), |el, d| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_color(t.ink_dim)
                                .child(d),
                        )
                    })
                    .into_any_element()
            }
            Body::NativeContinuation { lead, reason } => {
                let t = tokens(cx);
                step_static(cx)
                    .typed(Type::Ui)
                    .child(icon(Key::Repeat, Size::Xs).text_color(t.ink_dim))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(lead.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(t.ink_dim)
                            .child(reason.clone()),
                    )
                    .into_any_element()
            }
            Body::Exit {
                label,
                bad,
                remedy,
                stderr,
                auth_prompt,
            } => {
                let auth = auth_prompt.then(|| {
                    div()
                        .flex()
                        .justify_center()
                        .child(tracked(format!("auth:{id}"), self.auth_actions(id, cx)))
                });
                self.exit(
                    id,
                    label,
                    *bad,
                    remedy.as_deref(),
                    stderr.as_deref(),
                    auth,
                    cx,
                )
            }
            Body::Interrupted => {
                notice(rows::exit_label(ExitOutcome::Interrupted), false, cx).into_any_element()
            }
        }
    }

    fn user(&mut self, id: &str, user: &User, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let mut bubble = div()
            .max_w(relative(0.85))
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .rounded(zpx(8.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .px(zpx(14.))
            .py(zpx(10.));
        let created_at = self.sent_at.get(id).copied();
        if let Some(device) = &user.from {
            let when = created_at
                .map(|at| format!(" · {}", relative_time(at)))
                .unwrap_or_default();
            bubble = bubble.child(
                div()
                    .mb(zpx(4.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .rounded(zpx(3.))
                    .bg(t.info.opacity(0.1))
                    .px(zpx(6.))
                    .py(zpx(2.))
                    .typed(Type::Tag)
                    .text_color(t.info)
                    .child(icon(Key::Device, Size::Xs))
                    .child(format!("from {device}{when}")),
            );
        }
        if let Some(stage) = &user.stage {
            bubble = bubble.child(
                div()
                    .mb(zpx(4.))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(stage.to_uppercase()),
            );
        }
        if !user.text.is_empty() {
            let body = if let Some(incoming) = &user.incoming {
                self.incoming(id, incoming, cx)
            } else if let (Some(review), Some(_)) = (&user.review, &user.prompt) {
                self.review(id, review, cx)
            } else if let Some(name) = &user.prompt {
                self.prompt_card(id, name, &user.text, cx)
            } else {
                self.plain(id, Type::Body, cx)
            };
            bubble = bubble.child(div().w_full().child(body));
        }
        if !user.attachments.is_empty() {
            bubble = bubble.child(
                div()
                    .when(!user.text.is_empty(), |el| el.mt(zpx(8.)))
                    .child(attachments(&user.attachments, cx)),
            );
        }
        let group = SharedString::from(format!("user:{id}"));
        // The bubble shrinks to its text as a row item: GPUI's layout settles a row item's width
        // before its height, while a shrink-to-fit column item keeps a height measured wider than
        // it paints (a Markdown list with inline code then spills out below it).
        let row = div().flex().justify_end().child(bubble);
        div()
            .group(group.clone())
            .flex()
            .flex_col()
            .child(row)
            .child(self.user_toolbar(id, &user.text, created_at, group, cx))
            .into_any_element()
    }

    /// `IncomingMessageCard`: the sender's kind, title and links over the body.
    fn incoming(&mut self, id: &str, incoming: &Incoming, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let glyph = match incoming.kind {
            IncomingKind::Wake => Key::Wake,
            IncomingKind::Agent => Key::Agents,
            IncomingKind::Hyprlayer => Key::Server,
        };
        let ids = incoming.ids.join("\n");
        let title = div()
            .id(SharedString::from(format!("{id}#sender")))
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .when(!ids.is_empty(), |el| {
                el.tooltip(move |window, cx| Tooltip::new(ids.clone()).build(window, cx))
            })
            .child(icon(glyph, Size::Xs).flex_shrink_0().text_color(t.ink_dim))
            .child(
                div()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(incoming.title.clone()),
            );
        let links = incoming.links.iter().enumerate().map(|(i, link)| {
            let tracker = format!("row:{id}:link:{i}");
            let (glyph, tip) = match link {
                IncomingLink::Pr { url, .. } => (Key::External, url.clone()),
                IncomingLink::Agent { id, .. } => (Key::ArrowRight, id.clone()),
            };
            let (label, link) = (link.label().to_string(), link.clone());
            tracked(
                tracker.clone(),
                div()
                    .id(SharedString::from(tracker))
                    .relative()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(zpx(2.))
                    .rounded(zpx(3.))
                    .text_color(t.info)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| match &link {
                        IncomingLink::Pr { url, .. } => effects::open_link(url.clone(), cx),
                        IncomingLink::Agent { id, .. } => {
                            cx.emit(TranscriptEvent::OpenSender(id.clone()))
                        }
                    }))
                    .child(label)
                    .child(icon(glyph, Size::Xs)),
            )
        });
        let links: Vec<_> = links.collect();
        div()
            .flex()
            .flex_col()
            .gap(zpx(4.))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .typed(Type::UiSm)
                    .child(title)
                    .children(links),
            )
            .when(!incoming.body.is_empty(), |el| {
                el.child(self.report(id, &incoming.body, cx))
            })
            .into_any_element()
    }

    /// `UserMessageToolbar`: copy and rewind show on the message's hover; its time always shows.
    fn user_toolbar(
        &self,
        id: &str,
        text: &str,
        created_at: Option<f64>,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let button = |suffix: &str, key: Key, tip: &'static str| {
            let tracker = format!("row:{id}:{suffix}");
            let hover = group.clone();
            tracked(
                tracker.clone(),
                div()
                    .id(SharedString::from(tracker))
                    .relative()
                    .size(zpx(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.))
                    .cursor_pointer()
                    .opacity(0.)
                    .group_hover(hover, |s| s.opacity(1.))
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(icon(key, Size::Xs)),
            )
        };
        let copy_tip = match &self.copied {
            Some((copied, _)) if copied == id => "Copied",
            _ => "Copy prompt",
        };
        let (copied, owner) = (text.to_string(), id.to_string());
        let (model, item, prompt) = (self.model.clone(), id.to_string(), text.to_string());
        div()
            .mt(zpx(4.))
            .flex()
            .items_center()
            .justify_end()
            .gap(zpx(4.))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(button("copy", Key::Copy, copy_tip).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if !copied.is_empty() {
                        this.copy(&owner, &copied, cx)
                    }
                },
            )))
            .child(
                button("rewind", Key::Rewind, "Rewind to here").on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.rewind(&item, &prompt, cx))
                }),
            )
            .when_some(created_at, |el, at| {
                let tracker = format!("row:{id}:time");
                el.child(tracked(
                    tracker,
                    div().relative().ml(zpx(4.)).child(relative_time(at)),
                ))
            })
    }

    /// `PromptCard`.
    fn prompt_card(
        &mut self,
        id: &str,
        name: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let key = format!("{id}#prompt");
        let open = self.open.contains(&key);
        let lines = body.split('\n').count();
        let header = step(&key, cx)
            .on_click(self.toggler(key.clone(), cx))
            .child(icon(Key::Prompt, Size::Xs).text_color(t.accent))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(name.to_string()),
            )
            .child(div().flex_shrink_0().text_color(t.ink_dim).child(format!(
                "{lines} {}",
                if lines == 1 { "line" } else { "lines" }
            )))
            .child(chevron(open, None, cx));
        let expanded = open.then(|| {
            div()
                .mt(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(self.plain(&format!("{id}#body"), Type::Body, cx))
        });
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(header)
            .when_some(expanded, |el, body| el.child(body))
            .into_any_element()
    }

    fn review(&mut self, id: &str, review: &rows::Review, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let comments = if review.count == 1 {
            "comment"
        } else {
            "comments"
        };
        let mut card = div().flex().flex_col().gap(zpx(8.)).typed(Type::Ui).child(
            div()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .text_color(t.ink)
                .child(icon(Key::Review, Size::Xs).text_color(t.accent))
                .child(format!(
                    "Review · Changes requested · {} / {} viewed · {} {comments}",
                    review.viewed, review.files, review.count
                )),
        );
        if review.summary.is_some() {
            card = card.child(self.plain(&format!("{id}#summary"), Type::Body, cx));
        }
        let items = review.items.iter().map(|item| {
            div()
                .flex()
                .gap(zpx(8.))
                .h(zpx(24.))
                .items_center()
                .child(
                    div()
                        .font_family(fonts::mono().family)
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child(format!("{}:{}", item.path, item.line)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink)
                        .child(item.body.lines().next().unwrap_or_default().to_string()),
                )
        });
        card.child(
            div()
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(6.))
                .children(items),
        )
        .into_any_element()
    }

    pub fn goal_source(&self, cx: &App) -> Option<Entity<SessionGoal>> {
        self.goal.as_ref().map(|g| g.read(cx).source().clone())
    }

    /// The session's newest goal and its iteration that sent `message`; an earlier goal's
    /// iteration isn't in the detail.
    fn iteration_of<'a>(
        &self,
        message: Option<&str>,
        cx: &'a App,
    ) -> Option<(&'a Goal, &'a GoalIteration)> {
        let card = self.goal.as_ref()?.read(cx);
        let goal = card.goal(cx)?;
        let message = message?;
        let it = (card.iterations(cx).iter()).find(|it| it.client_message_id == message)?;
        Some((goal, it))
    }

    /// "Iteration N of max · elapsed · spend", or "Goal iteration" for one the detail lacks.
    fn iteration_label(&self, message: Option<&str>, cx: &App) -> String {
        let Some((goal, it)) = self.iteration_of(message, cx) else {
            return "Goal iteration".into();
        };
        let done = it.ended_at.map(|end| {
            [
                Some(elapsed(end - it.started_at)),
                iteration_spend(goal, it),
            ]
        });
        [Some(format!(
            "Iteration {} of {}",
            it.n, goal.limits.max_iterations
        ))]
        .into_iter()
        .chain(done.into_iter().flatten())
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// `closeIteration`: each checked iteration's strip and the row it sits above, `None` last.
    /// It closes at the next iteration, or at a message sent once its checks ran.
    fn strips(&self, cx: &App) -> Vec<(Option<String>, GoalIteration)> {
        let Some(card) = self.goal.as_ref().map(|g| g.read(cx)) else {
            return Vec::new();
        };
        if card.goal(cx).is_none() {
            return Vec::new();
        }
        let iterations = card.iterations(cx);
        let ended = |message: &str| {
            (iterations.iter())
                .find(|it| it.client_message_id == message)
                .and_then(|it| it.ended_at)
        };
        let (mut closed, open) = self.built.rows.iter().fold(
            (Vec::new(), None::<&str>),
            |(mut closed, open), row| match (&row.body, open) {
                (
                    Body::GoalIteration {
                        client_message_id: Some(message),
                        ..
                    },
                    _,
                ) => {
                    closed.extend(open.map(|o| (Some(row.id.clone()), o)));
                    (closed, Some(message.as_str()))
                }
                (Body::User(_), Some(o))
                    if ended(o)
                        .zip(self.sent_at.get(&row.id))
                        .is_some_and(|(end, at)| *at >= end) =>
                {
                    closed.push((Some(row.id.clone()), o));
                    (closed, None)
                }
                _ => (closed, open),
            },
        );
        closed.extend(open.map(|o| (None, o)));
        closed
            .into_iter()
            .filter_map(|(before, message)| {
                let it = iterations
                    .iter()
                    .find(|it| it.client_message_id == message)?;
                (!it.results.is_empty()).then(|| (before, it.clone()))
            })
            .collect()
    }

    /// `GoalCheckStrip`: closes each finished iteration in one line; Details opens its checks.
    fn strip(&self, it: &GoalIteration, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let failed = (it.results.iter())
            .filter(|r| r.outcome != GoalCheckOutcome::Pass)
            .count();
        let ms: f64 = it.results.iter().map(|r| f64::from(r.duration_ms)).sum();
        let tone = if failed > 0 { t.bad_ink } else { t.ok };
        let id = format!("goal-check-strip:{}", it.n);
        let details = format!("{id}:details");
        let (goal, n) = (it.goal_id.clone(), it.n);
        tracked(
            id.clone(),
            div()
                .relative()
                .ml(zpx(-6.))
                .mt(zpx(12.))
                .flex()
                .min_w_0()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(4.))
                .px(zpx(6.))
                .py(zpx(4.))
                .typed(Type::Ui)
                .child(
                    icon(if failed > 0 { Key::Failed } else { Key::Check }, Size::Xs)
                        .flex_none()
                        .text_color(tone),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(format!("Checks · iteration {}", it.n)),
                )
                .child(check_ticks(&it.results, cx))
                .child(div().flex_none().text_color(tone).child(strip_text(it)))
                .when(ms >= 1000., |el| {
                    el.child(
                        div()
                            .flex_none()
                            .font_family(fonts::MONO)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(elapsed(ms)),
                    )
                })
                .child(tracked(
                    details.clone(),
                    div()
                        .id(SharedString::from(details))
                        .relative()
                        .ml_auto()
                        .h(zpx(24.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(4.))
                        .rounded(zpx(3.))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(zpx(8.))
                        .typed(Type::UiSm)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink_2)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(move |_, _, cx| show_goal_checks(&goal, n, cx))
                        .child("Details")
                        .child(icon(Key::ChevronRight, Size::Xs)),
                )),
        )
        .into_any_element()
    }

    /// A Goal view timeline row's jump: the row whose item sent `message` scrolls to the top.
    pub fn jump_to_message(&mut self, message: &str, cx: &mut Context<Self>) {
        let item = self.model.read(cx).entry().and_then(|entry| {
            entry.view.items.iter().find_map(|it| match &it.kind {
                ItemKind::User {
                    client_message_id: Some(c),
                    ..
                } if c == message => Some(it.id.clone()),
                _ => None,
            })
        });
        if let Some(item) = item.filter(|id| self.built.rows.iter().any(|r| &r.id == id)) {
            self.anchor = Some(item);
            // With nothing to scroll, `follow` never sees a move that would stick it again.
            if f32::from(self.scroll.max_offset().y) > 0. {
                self.stuck = false;
            }
            cx.notify();
        }
    }

    /// `GoalIterationDivider`: replaces the iteration's prompt bubble.
    fn goal_iteration(
        &mut self,
        id: &str,
        message: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = self.iteration_label(message, cx).to_uppercase();
        let key = format!("{id}#goal");
        let open = self.open.contains(&key);
        let t = tokens(cx);
        let prompt = open.then(|| {
            let state = self.store.get(id);
            div()
                .id(SharedString::from(format!("{id}#prompt")))
                .mt(zpx(8.))
                .max_h(zpx(384.))
                .overflow_y_scroll()
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .p(zpx(12.))
                .text_color(t.ink_dim)
                .when_some(state, |el, state| {
                    el.child(markdown::view(state, cx).typed(Type::Body))
                })
        });
        div()
            .flex()
            .flex_col()
            .typed(Type::Label)
            .text_color(t.ink_dim.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(rule(t.edge))
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(zpx(6.))
                            .child(icon(Key::Goal, Size::Xs))
                            .child(label),
                    )
                    .child(rule(t.edge))
                    .child(
                        div()
                            .id(SharedString::from(key.clone()))
                            .flex_shrink_0()
                            .rounded(zpx(4.))
                            .px(zpx(4.))
                            .py(zpx(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                            .on_click(self.toggler(key.clone(), cx))
                            // A button resets `text-transform`, so the label's capitals stop here.
                            .child(if open { "Hide prompt" } else { "Show prompt" }),
                    ),
            )
            .when_some(prompt, |el, p| el.child(p))
            .into_any_element()
    }

    fn assistant(
        &mut self,
        id: &str,
        text: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        if !streaming {
            return self.md(id, text, cx);
        }
        let body = match text.is_empty() {
            true => div()
                .typed(Type::BodyLg)
                .text_color(t.ink_dim)
                .child("…")
                .into_any_element(),
            false => self.md(id, text, cx),
        };
        div()
            .child(body)
            .child(
                div()
                    .ml(zpx(2.))
                    .pt(zpx(2.))
                    .child(stream_cursor(t.ink_dim)),
            )
            .into_any_element()
    }

    fn thinking(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(
                step(&key, cx)
                    .on_click(self.toggler(id.to_string(), cx))
                    .text_color(t.ink_dim)
                    .child(div().w(zpx(8.)).flex_shrink_0().text_center().child("∴"))
                    .child(div().italic().child("Thinking"))
                    .child(chevron(open, Some(&key), cx)),
            )
            .when_some(
                open.then(|| self.store.get(&format!("{id}#text")))
                    .flatten(),
                |el, state| {
                    el.child(
                        div()
                            .mt(zpx(4.))
                            .border_l_1()
                            .border_color(t.edge)
                            .pl(zpx(12.))
                            .italic()
                            .text_color(t.ink_dim)
                            // `leading-prose`
                            .child(
                                markdown::view(state, cx)
                                    .typed(Type::Ui)
                                    .line_height(relative(1.65)),
                            ),
                    )
                },
            )
            .into_any_element()
    }

    /// `SkillChip`: a chip, not a step row; with instructions it toggles them.
    fn skill(
        &mut self,
        id: &str,
        name: &str,
        body: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let chip = div()
            .id(SharedString::from(format!("{id}#toggle")))
            .relative()
            .max_w_full()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .rounded(zpx(3.))
            .bg(t.accent_soft)
            .px(zpx(10.))
            .py(zpx(4.))
            .typed(Type::Meta)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(t.ink_2)
            .child(icon(Key::Skill, Size::Xs))
            .child(div().truncate().child(format!("{name} · skill")))
            .when(body.is_some(), |el| {
                let tip = SharedString::from(format!("row:{id}:skill:tip"));
                el.cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .tooltip(move |window, cx| {
                        let tip = tip.clone();
                        Tooltip::element(move |_, _| {
                            tracked(
                                tip.clone(),
                                div().relative().child("Show skill instructions"),
                            )
                        })
                        .build(window, cx)
                    })
                    .on_click(self.toggler(id.to_string(), cx))
            });
        let expanded = body.filter(|_| open).map(|body| {
            div()
                .mt(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(self.md(&format!("{id}#skill"), body, cx))
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .typed(Type::Ui)
            .child(tracked(format!("row:{id}:skill"), chip))
            .when_some(expanded, |el, body| el.child(body))
            .into_any_element()
    }

    fn tool_header(
        &self,
        id: &str,
        tool: &Tool,
        extra: Option<String>,
        hover_chevron: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        let file = tool.file.clone();
        step(&key, cx)
            .on_click(self.toggler(id.to_string(), cx))
            .child(status_dot(tool.status, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .when(file.is_some(), |el| el.gap(zpx(8.)))
                    .font_family(fonts::mono().family)
                    .child(
                        div()
                            .max_w(relative(0.6))
                            .flex_shrink_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(tool.label.clone()),
                    )
                    .when_some(file, |el, file| {
                        el.child(file_card(
                            id,
                            &tool.tool_use_id,
                            &file,
                            tool.has_diff,
                            &self.diffs,
                            &self.model,
                            cx,
                        ))
                    })
                    .when(!tool.args.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .min_w_0()
                                .text_color(t.ink_dim)
                                .child("(")
                                // GPUI keeps a cut text's box wider than the text, so ")" rides
                                // in both the text and the ellipsis to stay against them.
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_overflow(TextOverflow::Truncate("…)".into()))
                                        .child(format!("{})", tool.args)),
                                ),
                        )
                    }),
            )
            .when_some(extra, |el, extra| {
                el.child(div().flex_shrink_0().text_color(t.ink_dim).child(extra))
            })
            .child(chevron(open, hover_chevron.then_some(key.as_str()), cx))
    }

    fn tool(&mut self, id: &str, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let header = self.tool_header(id, tool, None, true, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if !open {
            if let Some(line) = &tool.line {
                let failed = tool.status == Status::Failed;
                block = block.child(
                    div()
                        .flex()
                        .gap(zpx(8.))
                        .pl(zpx(16.))
                        .font_family(fonts::mono().family)
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(div().text_color(t.ink_dim.opacity(0.5)).child("⎿"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(failed, |el| el.text_color(t.bad.opacity(0.9)))
                                .child(line.text.clone()),
                        )
                        .when(line.more > 0, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(t.ink_dim.opacity(0.6))
                                    .child(format!("… +{} lines", line.more)),
                            )
                        }),
                );
            }
            return block.into_any_element();
        }
        let mut body = div()
            .mt(zpx(4.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .border_l_1()
            .border_color(t.edge)
            .pl(zpx(12.));
        if !tool.input.is_empty() {
            body = body.child(self.pre(&format!("{id}#input"), 192., false, cx));
        }
        if let Some(skill) = &tool.skill_body {
            body = body.child(
                div()
                    .child(
                        div()
                            .mb(zpx(4.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child("SKILL INSTRUCTIONS"),
                    )
                    .child(self.md(&format!("{id}#skill"), skill, cx)),
            );
        }
        if let Some(result) = &tool.result {
            body = body.child(self.output(&format!("{id}#result"), result, cx));
        }
        block.child(body).into_any_element()
    }

    /// `ToolResultOutput`.
    fn output(&self, key: &str, result: &ToolResult, cx: &App) -> AnyElement {
        self.pre(key, 384., result.is_error, cx)
    }

    fn group(&mut self, id: &str, body: &Body, cx: &mut Context<Self>) -> AnyElement {
        let Body::Group {
            label,
            explored,
            running,
            failed,
            members,
        } = body
        else {
            return div().into_any_element();
        };
        let (explored, running, failed) = (*explored, *running, *failed);
        let t = tokens(cx);
        let open = self.open.contains(id);
        let header = step(&format!("{id}#toggle"), cx)
            .on_click(self.toggler(id.to_string(), cx))
            .text_color(t.ink_dim)
            .child(if running {
                spinner(Size::Xs, t.ink_dim).into_any_element()
            } else {
                icon(Key::Tool, Size::Xs).into_any_element()
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(!explored, |el| {
                        el.font_weight(gpui::FontWeight::MEDIUM).text_color(t.ink)
                    })
                    .child(label.to_string()),
            )
            .when(running && !explored, |el| el.child("· working…"))
            .when(failed > 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_color(t.bad.opacity(0.9))
                        .child(format!("· {failed} failed")),
                )
            })
            .child(chevron(open, None, cx));
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            let mut list = div()
                .mt(zpx(4.))
                .flex()
                .flex_col()
                .gap(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.));
            for member in members {
                list = list.child(self.row(member, cx));
            }
            block = block.child(list);
        }
        block.into_any_element()
    }

    fn agent_line(
        &mut self,
        id: &str,
        left: &Left,
        tool: &Tool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        let header = step(&key, cx)
            .on_click(self.toggler(id.to_string(), cx))
            .child(status_dot(tool.status, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap(zpx(4.))
                    .text_color(t.ink_dim)
                    .child(div().min_w_0().truncate().child(left.name.clone()))
                    .child(tracked(
                        format!("{id}#outcome"),
                        div()
                            .relative()
                            .flex_shrink_0()
                            .child(format!("· {}", left.outcome)),
                    )),
            )
            .child(chevron(open, None, cx));
        let mut block = div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(tracked(key.clone(), header.relative()));
        if open {
            block = block.child(self.run_body(id, tool, children, cx));
        }
        block.into_any_element()
    }

    fn subagent(
        &mut self,
        id: &str,
        tool: &Tool,
        tools: usize,
        running: bool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open.contains(id);
        let extra = (tools > 0).then(|| {
            format!(
                "{tools} tool{}{}",
                if tools == 1 { "" } else { "s" },
                if running { " · working…" } else { "" }
            )
        });
        let header = self.tool_header(id, tool, extra, false, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            block = block.child(self.run_body(id, tool, children, cx));
        }
        block.into_any_element()
    }

    /// A subagent's calls, then its result.
    fn run_body(
        &mut self,
        id: &str,
        tool: &Tool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = tokens(cx);
        // `space-y-2` between the list and the result; the list keeps its per-kind gaps.
        let list = children.iter().enumerate().fold(div(), |list, (i, child)| {
            let above = gap(i.checked_sub(1).map(|p| &children[p]), child);
            list.child(div().mt(zpx(above)).child(self.row(child, cx)))
        });
        let mut body = div()
            .mt(zpx(4.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .border_l_1()
            .border_color(t.edge)
            .pl(zpx(12.))
            .child(list);
        if let Some(result) = &tool.result {
            body = body.child(
                div()
                    .child(
                        div()
                            .mb(zpx(4.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child("RESULT"),
                    )
                    .child(self.output(&format!("{id}#result"), result, cx)),
            );
        }
        body
    }

    fn plan(&mut self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let card_id = format!("plan:{}", plan.tool_use_id);
        let meta = self.plan_meta(plan);
        let title = self.plan_title(plan);
        let hint = format!("{card_id}:hint");
        let active = self.previewing.as_deref() == Some(plan.tool_use_id.as_str());
        let wide = self.plan_wide.clone();
        let fits = wide
            .borrow()
            .get(&plan.tool_use_id)
            .copied()
            .unwrap_or(false);
        let measured = plan.tool_use_id.clone();
        let view = cx.entity_id();
        let clicked = plan.clone();
        tracked(
            card_id.clone(),
            div()
                .id(SharedString::from(card_id))
                .relative()
                .w_full()
                .max_w(zpx(420.))
                .flex()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(5.))
                .border_1()
                .bg(t.panel)
                .px(zpx(13.))
                .py(zpx(11.))
                .cursor_pointer()
                .map(|el| match active {
                    // `shadow-ring-active`: a 3px ring of ink at 13.3%.
                    true => el.border_color(t.ink).shadow(vec![gpui::BoxShadow {
                        color: t.ink.opacity(0.133),
                        offset: gpui::point(gpui::px(0.), gpui::px(0.)),
                        blur_radius: gpui::px(0.),
                        spread_radius: gpui::px(3.),
                        inset: false,
                    }]),
                    false => el.border_color(t.edge).hover(move |s| s.bg(t.panel_2)),
                })
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(TranscriptEvent::Preview(clicked.clone()))
                }))
                // `@[340px]` measures the content box: the padding box less 13px each side.
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let rem = window.rem_size();
                            let content = bounds.size.width - zpx(26.).to_pixels(rem);
                            let fits = content >= zpx(340.).to_pixels(rem);
                            // A refresh mid-draw is dropped: notify once the frame is done.
                            if wide.borrow_mut().insert(measured.clone(), fits) != Some(fits) {
                                cx.defer(move |cx| cx.notify(view));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(icon(PLAN_ICON, Size::Md).text_color(t.ink_dim))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Meta)
                                .tabular()
                                .text_color(t.ink_4)
                                .child(meta),
                        ),
                )
                .when(!active && fits, |el| {
                    el.child(tracked(
                        hint,
                        div()
                            .relative()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child("click to preview →"),
                    ))
                }),
        )
        .into_any_element()
    }

    fn permission(&mut self, p: &Permission, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match p.ask {
            Ask::Expired | Ask::Denied => {
                let tail = if p.ask == Ask::Expired {
                    "· expired"
                } else {
                    "· denied"
                };
                return div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Permissions, Size::Xs))
                    .child(
                        div()
                            .font_family(fonts::mono().family)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .when(p.ask == Ask::Expired && !p.summary.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::mono().family)
                                .child(p.summary.clone()),
                        )
                    })
                    .child(tail)
                    .into_any_element();
            }
            Ask::Open => {}
        }
        let rid = p.request_id.clone();
        let button = |suffix: &str| format!("permission:{rid}:{suffix}");
        let model = self.model.clone();
        let (allow, session, deny) = (model.clone(), model.clone(), model);
        let (r1, r2, r3, tool) = (rid.clone(), rid.clone(), rid.clone(), p.tool_name.clone());
        let detail = match &p.file {
            Some(file) => file_chip(file, cx).into_any_element(),
            None => div()
                .min_w_0()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(p.summary.clone())
                .into_any_element(),
        };
        q_card(cx)
            .child(card_title(Key::Permissions, "Permission required", cx))
            .child(
                div()
                    .mt(zpx(8.))
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .rounded(zpx(3.))
                    .border_1()
                    .border_color(t.warn.opacity(0.2))
                    .bg(t.surface.opacity(0.4))
                    .px(zpx(10.))
                    .py(zpx(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .child(detail),
            )
            .child(
                div()
                    .mt(zpx(10.))
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.))
                    .child(tracked(
                        button("allow"),
                        web_button(button("allow"), "Allow once", Look::Primary, Scale::Md, cx)
                            .on_click(move |_, _, cx| {
                                allow.update(cx, |m, cx| m.respond_permission(&r1, true, None, cx))
                            }),
                    ))
                    .child(tracked(
                        button("session"),
                        web_button(
                            button("session"),
                            "Allow for this agent",
                            Look::Ghost,
                            Scale::Md,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            session.update(cx, |m, cx| m.allow_for_session(&r2, &tool, cx))
                        }),
                    ))
                    .child(tracked(
                        button("deny"),
                        web_button(button("deny"), "Deny", Look::Danger, Scale::Md, cx).on_click(
                            move |_, _, cx| {
                                deny.update(cx, |m, cx| m.respond_permission(&r3, false, None, cx))
                            },
                        ),
                    )),
            )
            .into_any_element()
    }

    /// `AuthPromptCard`.
    fn auth_card(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let label = self
            .model
            .read(cx)
            .entry()
            .map_or("The agent", |e| harness_label(e.harness));
        tracked(
            format!("auth:{id}"),
            q_card(cx)
                .relative()
                .child(card_title(
                    Key::Lock,
                    &format!("{label} couldn't sign in"),
                    cx,
                ))
                .child(self.auth_actions(id, cx)),
        )
        .into_any_element()
    }

    /// `AuthActions`.
    fn auth_actions(&self, id: &str, cx: &mut Context<Self>) -> gpui::Div {
        let retry = format!("auth:{id}:retry");
        let settings = format!("auth:{id}:settings");
        let model = self.model.clone();
        let harness = model.read(cx).entry().and_then(|e| e.harness);
        let retrying = self.retrying(cx);
        div()
            .relative()
            .mt(zpx(10.))
            .flex()
            .flex_wrap()
            .gap(zpx(8.))
            .child(tracked(
                settings.clone(),
                web_button_state(
                    settings,
                    format!("Open {} settings", harness_label(harness)),
                    Look::Primary,
                    Scale::Md,
                    false,
                    retrying,
                    cx,
                )
                .when(!retrying, |el| {
                    el.on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(TranscriptEvent::OpenSettings(harness))
                    }))
                }),
            ))
            .child(tracked(
                retry.clone(),
                web_button_state(retry, "Retry", Look::Ghost, Scale::Md, retrying, false, cx)
                    .when(!retrying, |el| {
                        el.on_click(move |_, _, cx| model.update(cx, |m, cx| m.retry_auth(cx)))
                    }),
            ))
    }

    /// `ProtocolErrorBlock`.
    fn error(&mut self, id: &str, detail: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let body = open
            .then(|| self.store.get(&format!("{id}#raw")))
            .flatten()
            .map(|state| {
                div()
                    .id(SharedString::from(format!("{id}#raw")))
                    .border_t_1()
                    .border_color(t.edge)
                    .max_h(zpx(192.))
                    .overflow_y_scroll()
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .text_color(t.ink_dim)
                    .child(
                        markdown::view(state, cx)
                            .typed(Type::Meta)
                            .font_family(fonts::MONO),
                    )
            });
        div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(zpx(6.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .child(
                div()
                    .id(SharedString::from(format!("{id}#toggle")))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
                    .on_click(self.toggler(id.to_string(), cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(4.))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(icon(Key::Warning, Size::Xs).text_color(t.warn))
                            .child(detail.to_string()),
                    )
                    .child(chevron(open, None, cx)),
            )
            .when_some(body, |el, body| el.child(body))
            .into_any_element()
    }

    /// `CompactDivider`.
    fn compact(
        &mut self,
        id: &str,
        label: &str,
        summary: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let label = label.to_uppercase();
        let middle = match summary {
            Some(_) => div()
                .id(SharedString::from(format!("{id}#toggle")))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(zpx(4.))
                .rounded(zpx(4.))
                .px(zpx(4.))
                .py(zpx(2.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(self.toggler(id.to_string(), cx))
                .child(label)
                .child(chevron(open, None, cx))
                .into_any_element(),
            None => div().flex_shrink_0().child(label).into_any_element(),
        };
        let body = summary
            .filter(|_| open)
            .and_then(|_| self.store.get(&format!("{id}#summary")))
            .map(|state| {
                div()
                    .id(SharedString::from(format!("{id}#summary")))
                    .mt(zpx(8.))
                    .max_h(zpx(384.))
                    .overflow_y_scroll()
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .p(zpx(12.))
                    .text_color(t.ink_dim)
                    .child(markdown::view(state, cx))
            });
        div()
            .flex()
            .flex_col()
            .typed(Type::Label)
            .text_color(t.ink_dim.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(rule(t.edge))
                    .child(middle)
                    .child(rule(t.edge)),
            )
            .when_some(body, |el, b| el.child(b))
            .into_any_element()
    }

    /// `ExitNotice`: stderr shows only when there is no remedy.
    #[allow(clippy::too_many_arguments)]
    fn exit(
        &mut self,
        id: &str,
        label: &str,
        bad: bool,
        remedy: Option<&str>,
        stderr: Option<&str>,
        auth: Option<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let stderr = stderr
            .filter(|_| bad && remedy.is_none())
            .map(|_| self.pre(&format!("{id}#stderr"), 160., false, cx));
        notice(label, bad, cx)
            .when_some(remedy, |el, remedy| {
                el.child(
                    div()
                        .mt(zpx(4.))
                        .text_center()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(remedy.to_string()),
                )
            })
            .when_some(auth, |el, auth| el.child(auth))
            .when_some(stderr, |el, pre| el.child(div().mt(zpx(8.)).child(pre)))
            .into_any_element()
    }

    fn queued_chip(
        &mut self,
        index: usize,
        message: &QueuedMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let state = if message.client_message_id.is_some() {
            "Steering"
        } else if message.undelivered {
            "Not delivered: the session ended first. Queued to send again"
        } else {
            "Queued"
        };
        let cancel = self.can_withdraw || message.client_message_id.is_none();
        let model = self.model.clone();
        let cancel_id = format!("queued:{index}:cancel");
        let body = self.plain(&format!("queued#{index}"), Type::Body, cx);
        div()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .max_w(relative(0.85))
                    .min_w_0()
                    .rounded(zpx(8.))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .bg(t.panel_2.opacity(0.6))
                    .opacity(0.6)
                    .px(zpx(14.))
                    .py(zpx(10.))
                    .child(body)
                    .when(!message.attachments.is_empty(), |el| {
                        el.child(attachments(&message.attachments, cx))
                    }),
            )
            .child(
                div()
                    .mt(zpx(4.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Queued, Size::Xs))
                    .child(state)
                    .when(cancel, |el| {
                        el.child(tracked(
                            cancel_id.clone(),
                            div()
                                .id(SharedString::from(cancel_id))
                                .relative()
                                .size(zpx(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(zpx(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                                .on_click(move |_, _, cx| {
                                    model.update(cx, |m, cx| m.cancel_queued(index, cx))
                                })
                                .child(icon(Key::Close, Size::Xs)),
                        ))
                    }),
            )
            .into_any_element()
    }
}

/// `ReviewCard`: the diff and notes the review holds, `Review changes` and Ship.
pub(super) fn review_card(card: &Card, workstream: &Workstream, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let stat = |label: &'static str, value: String| {
        div()
            .flex()
            .items_baseline()
            .gap(zpx(6.))
            .child(div().text_color(t.ink_dim).child(label))
            .child(div().text_color(t.ink).child(value))
    };
    tracked(
        "ready",
        div()
            .relative()
            .max_w(zpx(520.))
            .flex()
            .flex_col()
            .gap(zpx(10.))
            .rounded(zpx(5.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(12.))
            .py(zpx(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .child(icon(Key::Review, Size::Sm).text_color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Ui)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Ready for review"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.))
                            .typed(Type::Meta)
                            .tabular()
                            .child(
                                div()
                                    .text_color(t.diff_add)
                                    .child(format!("+{}", card.additions)),
                            )
                            .child(
                                div()
                                    .text_color(t.diff_del)
                                    .child(format!("−{}", card.deletions)),
                            ),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.))
                    .child(
                        div()
                            .truncate()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(fonts::mono().family)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(format!("{} → {}", card.branch, card.base)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(zpx(20.))
                    .typed(Type::Ui)
                    .child(stat("Files", format!("{} changed", card.files)))
                    .child(stat(
                        "Notes",
                        format!("{} · {} unresolved", card.notes, card.unresolved),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(tracked(
                        "ready-review",
                        sm(button(
                            "ready-review",
                            "Review changes",
                            Variant::Primary,
                            cx,
                        ))
                        .children(
                            keymap::shown_chord("ws.review", cx).map(|chord| {
                                hyprlayer_ui::type_scale::chord_hint(&chord).opacity(0.7)
                            }),
                        )
                        .on_click({
                            let workstream = workstream.clone();
                            move |_, _, cx| {
                                review::request_open_at(&workstream, Default::default(), cx)
                            }
                        }),
                    ))
                    .children(changes::ship::ship_button(
                        "ready-ship",
                        &workstream.id,
                        Variant::Subtle,
                        cx,
                    )),
            ),
    )
    .into_any_element()
}

/// `gapForKinds`: space above a row by what it and the row before it are.
fn gap(prev: Option<&Row>, row: &Row) -> f32 {
    let quiet = |r: &Row| {
        matches!(
            r.body,
            Body::Tool(_)
                | Body::Thinking { .. }
                | Body::Group { .. }
                | Body::Subagent { .. }
                | Body::Plan(_)
                | Body::Skill { tool: true, .. }
        )
    };
    match prev {
        None => 0.,
        // A goal iteration's divider stands in for its user turn.
        Some(_) if matches!(row.body, Body::User(_) | Body::GoalIteration { .. }) => 20.,
        Some(_) if matches!(row.body, Body::Assistant { .. }) => 16.,
        Some(p) if quiet(row) => {
            if quiet(p) {
                4.
            } else {
                8.
            }
        }
        Some(_) => 12.,
    }
}

/// `STEP_ROW`: `-ml-1.5` widens it 6px into the gutter, so its content lines up with the prose.
fn step(id: &str, cx: &App) -> gpui::Stateful<gpui::Div> {
    let edge = tokens(cx).edge;
    step_static(cx)
        .id(SharedString::from(id.to_string()))
        .group(SharedString::from(id.to_string()))
        .cursor_pointer()
        .hover(move |s| s.bg(edge.opacity(0.5)))
}

fn step_static(_cx: &App) -> gpui::Div {
    div()
        .ml(zpx(-6.))
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(6.))
        .py(zpx(4.))
        .rounded(zpx(4.))
}

/// `StepChevron`: with `hover_group`, a closed row shows it only while hovered.
fn chevron(open: bool, hover_group: Option<&str>, cx: &App) -> impl IntoElement {
    let key = if open {
        Key::ChevronDown
    } else {
        Key::ChevronRight
    };
    div()
        .ml_auto()
        .flex_shrink_0()
        .text_color(tokens(cx).ink_dim)
        .when_some(hover_group.filter(|_| !open), |el, group| {
            el.opacity(0.)
                .group_hover(SharedString::from(group.to_string()), |s| s.opacity(1.))
        })
        .child(icon(key, Size::Xs))
}

fn status_dot(status: Status, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let dot = |c: Hsla| {
        div()
            .flex_shrink_0()
            .size(zpx(8.))
            .rounded_full()
            .bg(c)
            .into_any_element()
    };
    match status {
        Status::Running => spinner(Size::Xs, t.ink_dim).into_any_element(),
        Status::Done => dot(t.ok),
        Status::Failed => dot(t.bad),
        Status::Pending => dot(t.ink_dim.opacity(0.5)),
    }
}

/// `FileChip`, as the permission card shows a path.
fn file_chip(path: &str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .min_w_0()
        .truncate()
        .rounded(zpx(4.))
        .bg(t.edge.opacity(0.6))
        .px(zpx(6.))
        .py(zpx(2.))
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .child(base_name(path).to_string())
}

/// Resolves a tool's edit diff from cache or computes it lazily from the session model.
fn resolve_diff(
    diffs: &RefCell<DiffCache>,
    model: &gpui::WeakEntity<SessionModel>,
    tool_use_id: &str,
    cx: &App,
) -> Option<EditDiff> {
    let model = model.upgrade()?;
    let entry = model.read(cx).entry()?;
    let (name, input) = entry.view.items.iter().find_map(|it| match &it.kind {
        ItemKind::Tool {
            tool_use_id: id,
            name,
            input,
            ..
        } if id == tool_use_id => Some((name.as_str(), input.as_str())),
        _ => None,
    })?;
    diffs.borrow_mut().get_or_compute(tool_use_id, name, input)
}

/// `FileCard`: a file tool's path; an edit's diff opens on hover and computes lazily.
fn file_card(
    id: &str,
    tool_use_id: &str,
    path: &str,
    has_diff: bool,
    diffs: &Rc<RefCell<DiffCache>>,
    model: &Entity<SessionModel>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let glyph = if has_diff { Key::Edit } else { Key::Doc };
    let card = div()
        .max_w(zpx(224.))
        .flex()
        .items_center()
        .gap(zpx(4.))
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
        .p(zpx(2.))
        .pr(zpx(4.))
        .text_color(t.ink)
        .child(
            div()
                .size(zpx(22.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(4.))
                .text_color(t.ink_dim)
                .child(icon(glyph, Size::Xs)),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .px(zpx(2.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(base_name(path).to_string()),
        );
    let tracker = format!("file:{id}");
    if !has_diff {
        return tracked(tracker, card.relative()).into_any_element();
    }
    let path = path.to_string();
    let tool_use_id = tool_use_id.to_string();
    let popover_id = format!("diff:{id}");
    let diffs = diffs.clone();
    let model = model.downgrade();
    HoverCard::new(SharedString::from(tracker.clone()))
        .open_delay(Duration::ZERO)
        .close_delay(Duration::from_millis(120))
        .appearance(false)
        .anchor(gpui::Anchor::TopLeft)
        .trigger(tracked(tracker, card.relative()))
        .content(
            move |_, _, cx| match resolve_diff(&diffs, &model, &tool_use_id, cx) {
                Some(diff) => {
                    tracked(popover_id.clone(), diff_popover(&path, &diff, cx)).into_any_element()
                }
                None => div().into_any_element(),
            },
        )
        .into_any_element()
}

/// `DiffPopover`: 520 wide, at most 320 tall.
fn diff_popover(path: &str, diff: &EditDiff, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    let line = |l: &DiffLine| {
        let (bg, ink) = match l.kind {
            DiffKind::Add => (t.ok.opacity(0.1), t.tints.diff_add),
            DiffKind::Del => (t.bad.opacity(0.1), t.tints.diff_del),
            DiffKind::Hunk => (gpui::transparent_black(), t.brand),
            DiffKind::Context => (gpui::transparent_black(), t.ink_dim),
        };
        div()
            .px(zpx(4.))
            .bg(bg)
            .text_color(ink)
            .whitespace_nowrap()
            .child(if l.text.is_empty() {
                " ".to_string()
            } else {
                l.text.clone()
            })
    };
    div()
        .relative()
        .mt(zpx(6.))
        .w(zpx(520.))
        .overflow_hidden()
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::pop(cx))
        .typed(Type::Meta)
        .child(
            div()
                .flex()
                .items_center()
                .gap(zpx(8.))
                .border_b_1()
                .border_color(t.edge)
                .px(zpx(10.))
                .py(zpx(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_dim)
                        .child(path.to_string()),
                )
                .when(diff.additions > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(t.tints.diff_add)
                            .child(format!("+{}", diff.additions)),
                    )
                })
                .when(diff.deletions > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(t.tints.diff_del)
                            .child(format!("-{}", diff.deletions)),
                    )
                }),
        )
        .child(
            div()
                .id("diff:lines")
                .max_h(zpx(320. - 32.))
                .overflow_scroll()
                .p(zpx(8.))
                .font_family(fonts::MONO)
                .children(diff.lines.iter().map(line)),
        )
}

/// The strip's outcome: "N failed", or "All N passed".
fn strip_text(it: &GoalIteration) -> String {
    match (it.results.iter())
        .filter(|r| r.outcome != GoalCheckOutcome::Pass)
        .count()
    {
        0 => format!("All {} passed", it.results.len()),
        failed => format!("{failed} failed"),
    }
}

/// `showGoalChecks`, on the shell.
fn show_goal_checks(goal: &str, n: u32, cx: &mut App) {
    if let Some(nav) = cx
        .try_global::<crate::navigation::Services>()
        .map(|s| s.nav.clone())
    {
        let _ = nav.update(cx, |nav, cx| nav.show_goal_checks(goal, n, cx));
    }
}

fn rule(color: Hsla) -> impl IntoElement {
    div().h(zpx(1.)).flex_1().bg(color)
}

fn boundary(label: &str, color: Hsla, line: Hsla, _cx: &App) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .typed(Type::Label)
        .text_color(color)
        .child(rule(line))
        .child(div().flex_shrink_0().child(label.to_uppercase()))
        .child(rule(line))
        .into_any_element()
}

fn notice(label: &str, bad: bool, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    let (edge, bg, ink) = if bad {
        (t.tints.fail_card_border, t.tints.fail_card_bg, t.bad_ink)
    } else {
        (t.line_strong, t.panel, t.ink_dim)
    };
    div()
        .flex()
        .flex_col()
        .rounded(zpx(6.))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .px(zpx(12.))
        .py(zpx(8.))
        .shadow(elevation::card(cx))
        .child(
            div()
                .text_center()
                .typed(Type::Ui)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child(label.to_string()),
        )
}

/// `rounded-card border-q-card-border bg-q-card-bg p-3.5 shadow-card`.
fn q_card(cx: &App) -> gpui::Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .rounded(zpx(5.))
        .border_1()
        .border_color(t.tints.q_card_border)
        .bg(t.tints.q_card_bg)
        .p(zpx(14.))
        .shadow(elevation::card(cx))
}

fn card_title(key: Key, title: &str, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .text_color(tokens(cx).tints.q_label)
        .child(icon(key, Size::Sm))
        .child(
            div()
                .typed(Type::Body)
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(title.to_string()),
        )
}

/// `AttachmentCards`: inline chips; a local target's attachments open on click without
/// synchronously stating the disk in render.
pub fn attachments(list: &[Attachment], cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let local = cx
        .try_global::<crate::services::Services>()
        .is_none_or(|s| {
            !matches!(
                s.connection.read(cx).target(),
                hyprlayer_client::hosts::Target::Remote(_)
            )
        });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(zpx(6.))
        .children(list.iter().enumerate().map(move |(i, a)| {
            let thumb = if a.kind == AttachmentKind::Image && local {
                img(std::path::PathBuf::from(&a.path))
                    .size(zpx(22.))
                    .rounded(zpx(4.))
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element()
            } else {
                div()
                    .size(zpx(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Doc, Size::Xs))
                    .into_any_element()
            };
            let path = std::path::PathBuf::from(&a.path);
            div()
                .max_w(zpx(224.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(zpx(4.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .p(zpx(2.))
                .pr(zpx(4.))
                .typed(Type::Ui)
                .text_color(t.ink)
                .child(div().flex_shrink_0().child(thumb))
                .child(
                    div()
                        .id(SharedString::from(format!("attachment:{i}:{}", a.path)))
                        .min_w_0()
                        .truncate()
                        .px(zpx(2.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .when(local, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.text_color(t.accent))
                                .on_click(move |_, _, cx| cx.open_with_system(&path))
                        })
                        .child(a.name.clone()),
                )
        }))
}

/// `SyncSkeletonTail`: two rows, each an avatar beside its bars. While `column` (the bars' width
/// from last frame's layout) is set they shimmer, else they sit still at 75%.
fn held_placeholder(t: Tokens, column: Option<Pixels>, rem: Pixels) -> impl IntoElement {
    let fill = t.edge.opacity(0.7);
    // `w` is a share of the column, or else a fixed width.
    let piece = move |w: Result<f32, f32>, h: f32| {
        let base = div().flex_shrink_0().h(zpx(h)).rounded(zpx(3.)).bg(fill);
        let base = match w {
            Ok(share) => base.w(relative(share)),
            Err(fixed) => base.w(zpx(fixed)),
        };
        match column {
            Some(column) => {
                let sweep = w.map_or_else(|fixed| zpx(fixed).to_pixels(rem), |s| column * s);
                base.relative()
                    .overflow_hidden()
                    .child(shimmer(sweep, t.ink.opacity(0.1)))
            }
            None => base.opacity(0.75),
        }
    };
    let row = move |i: usize, bars: Div| {
        let avatar = piece(Err(22.), 22.).relative().rounded(zpx(6.));
        div()
            .flex()
            .gap(zpx(10.))
            .child(tracked(format!("transcript:held:avatar:{i}"), avatar))
            .child(bars)
    };
    let bars = || div().min_w_0().flex_1().flex().flex_col().gap(zpx(6.));
    tracked("transcript:held", div().relative())
        .mt(zpx(20.))
        .flex()
        .flex_col()
        .gap(zpx(16.))
        .child(row(
            0,
            bars()
                .pt(zpx(4.))
                .child(piece(Err(128.), 12.))
                .child(piece(Ok(0.6), 10.)),
        ))
        .child(row(
            1,
            bars()
                .child(piece(Ok(1.), 36.))
                .child(piece(Ok(0.92), 10.))
                .child(piece(Ok(0.5), 10.)),
        ))
}

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let t = tokens(cx);
        let older = self.built.start > 0;
        if let Some(follow) = self.follow() {
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = this.update(cx, |this, cx| match follow {
                    Follow::Page => this.page_down(cx),
                    Follow::Restuck => this.restuck(cx),
                });
            });
        }
        let held_below = self.built.hidden();
        let overflows = f32::from(self.scroll.max_offset().y) > 0.;
        let strips = self.strips(cx);
        let jump = self.jump.take();
        let mut jump_at = None;
        let mut divider_child = None;
        let rows = std::mem::take(&mut self.built.rows);
        let reading = !self.stuck;
        // Each row's column child, for the reader's place.
        let mut row_children: Vec<(usize, String)> = Vec::new();
        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 4);
        let mut anchored: Option<usize> = None;
        if older {
            children.push(
                tracked(
                    "transcript:older",
                    div()
                        .id("transcript:older")
                        .relative()
                        .mb(zpx(20.))
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("transcript:older:button")
                                .label("Show earlier turns")
                                .small()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| this.show_earlier(cx))),
                        ),
                )
                .into_any_element(),
            );
        }
        let divider = self.divider.clone();
        let fresh_from = (self.fresh_until)
            .filter(|until| Instant::now() < *until)
            .and(divider.as_ref().map(|(at, _)| *at));
        let card = self.ready.read(cx).shows(cx).then(|| self.ready.clone());
        let before = card.as_ref().and(self.ready_before.clone());
        let goal = self.goal.clone().filter(|g| g.read(cx).shown(cx).is_some());
        let goal_before = goal.as_ref().and(self.goal_before.clone());
        for (i, row) in rows.iter().enumerate() {
            for (_, it) in strips
                .iter()
                .filter(|(before, _)| before.as_deref() == Some(row.id.as_str()))
            {
                children.push(self.strip(it, cx));
            }
            if let Some(goal) = goal
                .as_ref()
                .filter(|_| goal_before.as_deref() == Some(row.id.as_str()))
            {
                children.push(goal.clone().into_any_element());
            }
            if let Some(card) = card
                .as_ref()
                .filter(|_| before.as_deref() == Some(row.id.as_str()))
            {
                children.push(div().mt(zpx(16.)).child(card.clone()).into_any_element());
            }
            if let Some((at, device)) = divider.as_ref().filter(|(at, _)| *at == i) {
                let _ = at;
                divider_child = Some(children.len());
                children.push(
                    tracked("transcript:divider", div().relative())
                        .mt(zpx(if i > 0 { 20. } else { 0. }))
                        .child(boundary(
                            &format!("New from {device}"),
                            t.info,
                            t.info.opacity(0.3),
                            cx,
                        ))
                        .into_any_element(),
                );
            }
            let element = self.row(row, cx);
            if jump.as_deref() == Some(row.id.as_str()) {
                jump_at = Some(children.len());
            }
            let tracker = format!("row:{}", row.id);
            if self.anchor.as_deref() == Some(row.id.as_str()) {
                anchored = Some(children.len());
            }
            if self.anchor_end.as_deref() == Some(row.id.as_str()) {
                self.anchor_end_at.set(Some(children.len()));
            }
            if reading {
                row_children.push((children.len(), row.id.clone()));
            }
            let element = tracked(
                tracker,
                div()
                    .relative()
                    .mt(zpx(gap(i.checked_sub(1).map(|p| &rows[p]), row)))
                    .child(element),
            );
            children.push(match fresh_from.is_some_and(|at| i >= at) {
                true => sync_in(&row.id, element),
                false => element.into_any_element(),
            });
        }
        let last_row_at = children.len().checked_sub(1).filter(|_| !rows.is_empty());
        let ends_on_reply = rows
            .last()
            .is_some_and(|r| matches!(r.body, Body::Assistant { .. }));
        if let Some(at) = anchored {
            self.anchor = None;
            self.anchor_at.set(Some(at));
        }
        self.anchor_end = None;
        // What follows the newest row waits with it while turns are held below.
        for (_, it) in strips
            .iter()
            .filter(|(before, _)| before.is_none() && !held_below)
        {
            children.push(self.strip(it, cx));
        }
        if let Some(goal) = goal.filter(|_| goal_before.is_none() && !held_below) {
            children.push(goal.into_any_element());
        }
        if let Some(card) = card.filter(|_| before.is_none() && !held_below) {
            children.push(div().mt(zpx(16.)).child(card).into_any_element());
        }
        self.built.rows = rows;
        self.painted = self.rows_rev;
        if self.held && !held_below {
            // The bars' column: the 90% content column less the avatar and its gap.
            let pane = self.scroll.bounds().size.width - zpx(40.).to_pixels(window.rem_size());
            let column = (pane * 0.9 - zpx(32.).to_pixels(window.rem_size())).max(gpui::px(0.));
            let shimmer = (self.syncing && column > gpui::px(0.)).then_some(column);
            children.push(held_placeholder(t, shimmer, window.rem_size()).into_any_element());
        }
        let queued = match held_below {
            true => Vec::new(),
            false => std::mem::take(&mut self.queued),
        };
        for (i, message) in queued.iter().enumerate() {
            let chip = self.queued_chip(i, message, cx);
            children.push(div().mt(zpx(20.)).child(chip).into_any_element());
        }
        if !held_below {
            self.queued = queued;
        }
        // The reply's last paragraph keeps its 12px `my-3` in Tauri; markdown drops it in the row.
        if ends_on_reply && !held_below && last_row_at == children.len().checked_sub(1) {
            children.push(div().h(zpx(12.)).into_any_element());
        }
        if self.stuck {
            self.scroll.scroll_to_bottom();
        }
        let (anchor_at, scroll) = (self.anchor_at.clone(), self.scroll.clone());
        let anchor_end_at = self.anchor_end_at.clone();
        let pad = zpx(20.).to_pixels(window.rem_size());
        let (seen, divider_span, model) = (
            self.divider_seen.clone(),
            self.divider_span.clone(),
            self.model.clone(),
        );
        let this = cx.entity().downgrade();
        if !reading {
            self.place.take();
        }
        let place = self.place.clone();
        // Only on the frames that need it: the listener makes gpui measure every child.
        let measure = reading
            || anchor_at.get().is_some()
            || anchor_end_at.get().is_some()
            || jump_at.is_some()
            || divider_child.is_some();
        let column = div()
            .mx_auto()
            .w(relative(0.9))
            .children(children)
            .when(measure, |el| {
                el.on_children_prepainted(move |bounds, _, cx| {
                    // An anchor or a jump moves the reader itself.
                    let moving = anchor_at.get().is_some()
                        || anchor_end_at.get().is_some()
                        || jump_at.is_some();
                    if moving {
                        place.take();
                    } else if reading && hold_place(&place, &scroll, &bounds, &row_children) {
                        redraw(&this, cx);
                    }
                    if let Some(child) = anchor_at.take().and_then(|at| bounds.get(at).copied()) {
                        let offset = scroll.offset();
                        scroll.set_offset(gpui::point(
                            offset.x,
                            offset.y + scroll.bounds().top() - child.top(),
                        ));
                        redraw(&this, cx);
                    }
                    if let Some(child) = anchor_end_at.take().and_then(|at| bounds.get(at).copied())
                    {
                        let offset = scroll.offset();
                        let bottom = scroll.bounds().bottom() - pad;
                        scroll
                            .set_offset(gpui::point(offset.x, offset.y + bottom - child.bottom()));
                        redraw(&this, cx);
                    }
                    if let Some(at) = jump_at {
                        center(&scroll, bounds.get(at));
                        redraw(&this, cx);
                    }
                    let divider = divider_child.and_then(|at| bounds.get(at));
                    divider_span.set(divider.map(|b| {
                        let y = scroll.offset().y;
                        (b.top() - y, b.bottom() - y)
                    }));
                    if read_past(divider, scroll.bounds(), &seen) {
                        let model = model.clone();
                        cx.defer(move |cx| model.update(cx, |m, cx| m.clear_divider(cx)));
                    }
                })
            });
        let fresh = self.new_turns();
        let pill = match (fresh, held_below) {
            (0, false) => None,
            (0, true) => Some(match self.built.hidden_turns {
                0 => "Jump to latest".to_string(),
                n => turns_label(n as u64),
            }),
            (n, _) => Some(turns_label(n)),
        };
        let scroller = div()
            .id("transcript")
            .relative()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(Self::on_scroll))
            .p(zpx(20.))
            // WebKit's 8px scrollbar takes its width from the content while it shows.
            .when(overflows, |el| el.pr(zpx(28.)))
            .text_color(t.ink)
            .child(column);
        let rem = window.rem_size();
        let len = move |v: f32| zpx(v).to_pixels(rem);
        // Tracked outside the scroller: its probe inside would add the padding to the content.
        // `SessionView` caches this view: its root fills the slot the cache lays out.
        tracked("transcript", div().relative().size_full())
            .child(scroller)
            .child(
                Scrollbar::vertical(&self.scroll)
                    .mode(ScrollbarMode::Always)
                    .styles(|s| {
                        // `::-webkit-scrollbar`: 8px, a 2px transparent border round the thumb.
                        let thumb = |s: ScrollbarThumbStyle, c| {
                            s.bg(c).width(len(4.)).inset(len(2.)).radius(len(9999.))
                        };
                        s.track(|s| s.bg(gpui::transparent_black()).width(len(8.)))
                            .thumb(|s| thumb(s, t.panel_2))
                            .thumb_hover(|s| thumb(s, t.edge))
                            .thumb_active(|s| thumb(s, t.edge))
                    }),
            )
            .when_some(pill, |el, label| el.child(latest_pill(label, cx)))
    }
}

const FRESH: Duration = Duration::from_millis(400);

/// `animate-sync-in`: a one-shot rise and fade, eased as `cubic-bezier(0.16,1,0.3,1)`.
fn sync_in(id: &str, row: impl IntoElement) -> AnyElement {
    let ease = |t: f32| {
        if t >= 1. {
            1.
        } else {
            1. - 2f32.powf(-10. * t)
        }
    };
    div()
        .relative()
        .child(row)
        .with_animation(
            SharedString::from(format!("sync-in:{id}")),
            Animation::new(Duration::from_millis(280)).with_easing(ease),
            |el, d| el.opacity(d).top(zpx(4. * (1. - d))),
        )
        .into_any_element()
}

/// `SyncDivider`'s observer: the divider was in `view`, then left it through the top. A pin to the
/// bottom can carry it off before it ever showed; that isn't reading past it.
fn read_past(divider: Option<&Bounds<Pixels>>, view: Bounds<Pixels>, seen: &Cell<bool>) -> bool {
    let Some(divider) = divider else {
        return false;
    };
    if divider.bottom() > view.top() && divider.top() < view.bottom() {
        seen.set(true);
        return false;
    }
    let passed = seen.get() && divider.bottom() < view.top();
    if passed {
        seen.set(false);
    }
    passed
}

/// The offset lands on the next frame, and `refresh` is a no-op mid-draw.
fn redraw(transcript: &WeakEntity<Transcript>, cx: &mut App) {
    let transcript = transcript.clone();
    cx.defer(move |cx| {
        let _ = transcript.update(cx, |_, cx| cx.notify());
    });
}

/// After a new width has reflowed the column, puts the reader's row back; otherwise reads their
/// place. `rows` names the column children that are rows. True if the offset moved.
fn hold_place(
    place: &RefCell<Option<Place>>,
    scroll: &ScrollHandle,
    bounds: &[Bounds<Pixels>],
    rows: &[(usize, String)],
) -> bool {
    let view = scroll.bounds();
    let rows = || {
        rows.iter()
            .filter_map(|(at, id)| bounds.get(*at).map(|b| (id.as_str(), *b)))
    };
    let Some(width) = bounds.first().map(|b| b.size.width) else {
        return false;
    };
    let mut place = place.borrow_mut();
    match place.as_mut().and_then(|p| p.reflow(width, view, rows())) {
        Some(by) => {
            let offset = scroll.offset();
            scroll.set_offset(gpui::point(offset.x, offset.y + by));
            by != gpui::px(0.)
        }
        None => {
            *place = Place::read(width, view, rows());
            false
        }
    }
}

/// `scrollIntoView({ block: "center" })`, or the top when the row is taller than the pane.
fn center(scroll: &ScrollHandle, row: Option<&Bounds<Pixels>>) {
    let Some(row) = row else {
        return;
    };
    let (view, offset) = (scroll.bounds(), scroll.offset());
    let room = view.size.height - row.size.height;
    let top = view.top()
        + if room > gpui::px(0.) {
            room / 2.
        } else {
            gpui::px(0.)
        };
    let max = f32::from(scroll.max_offset().y);
    let y = f32::from(offset.y + top - row.top()).clamp(-max, 0.);
    scroll.set_offset(gpui::point(offset.x, gpui::px(y)));
}

fn turns_label(count: u64) -> String {
    format!("{count} new {}", if count == 1 { "turn" } else { "turns" })
}

/// The pill over the transcript's foot that leads back to the latest.
fn latest_pill(label: String, cx: &mut Context<Transcript>) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .absolute()
        .bottom(zpx(12.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(tracked(
            "transcript:latest",
            div()
                .id("transcript:latest")
                .relative()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .rounded_full()
                .border_1()
                .border_color(t.info.opacity(0.4))
                .bg(t.panel)
                .px(zpx(12.))
                .py(zpx(4.))
                .shadow(elevation::pop(cx))
                .typed(Type::Meta)
                .text_color(t.info)
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_bottom(cx)))
                .child(icon(Key::ArrowDown, Size::Xs))
                .child(label),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::features::session::kept::Kept;
    use crate::features::session::model::Watch;
    use crate::features::session::store::tests::restored;
    use gpui::AppContext as _;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::{SessionEvent, Stage};
    use hyprlayer_models::{Rgb, TerminalTheme, WorkstreamStatus, WorktreeMode};
    use hyprlayer_server::streams::SessionFrame;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn partial_text_batch_updates_tail_row_without_rebuilding(cx: &mut gpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!("hl-stream-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.stream".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![SessionEvent::UserMessage {
                text: "hi".into(),
                stage: None,
                prompt_name: None,
                client_message_id: None,
                author: None,
            }],
            true,
        );

        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let ready = cx.new(|cx| Ready::new(model.clone(), ws, connection.clone(), io.clone(), cx));
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                ready,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        // Opening PartialText creates a new streaming assistant row (structural).
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: "Hello".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let (tail_id, rebuilds_before, struct_before, stream_before) = cx.read(|cx| {
            let tail_id = transcript
                .read(cx)
                .built
                .rows
                .last()
                .expect("tail assistant row")
                .id
                .clone();
            (
                tail_id,
                transcript.read(cx).built_at,
                model.read(cx).structural_rev(),
                model.read(cx).stream_rev(),
            )
        });

        // A batch of PartialText deltas into the open row must take the streaming fast path.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: " world".into(),
                        parent_id: None,
                    }),
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: "!".into(),
                        parent_id: None,
                    }),
                ],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before);
            assert_eq!(model.read(cx).stream_rev(), stream_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before);
            let last = t.built.rows.last().expect("tail row");
            assert_eq!(last.id, tail_id);
            match &last.body {
                Body::Assistant {
                    text, streaming, ..
                } => {
                    assert_eq!(text, "Hello world!");
                    assert!(streaming);
                }
                other => panic!("expected streaming assistant row, got {other:?}"),
            }
            let rendered = t
                .store
                .get(&tail_id)
                .expect("tail TextViewState synced")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "Hello world!");
        });

        // A structural event (TurnDone) advances structural_rev and triggers a full rebuild.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::TurnDone {
                    cost_usd: None,
                    num_turns: None,
                    context_tokens: None,
                    turn_status: None,
                    thread_tokens: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before + 1);
            match &t.built.rows.last().expect("tail row").body {
                Body::Assistant { streaming, .. } => assert!(!streaming),
                other => panic!("expected finalized assistant row, got {other:?}"),
            }
        });
    }

    #[gpui::test]
    fn partial_text_grows_mounted_assistant_when_hidden_task_update_follows(
        cx: &mut gpui::TestAppContext,
    ) {
        let root =
            std::env::temp_dir().join(format!("hl-stream-hidden-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.stream.hidden".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![SessionEvent::UserMessage {
                text: "hi".into(),
                stage: None,
                prompt_name: None,
                client_message_id: None,
                author: None,
            }],
            true,
        );

        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let ready = cx.new(|cx| Ready::new(model.clone(), ws, connection.clone(), io.clone(), cx));
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                ready,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        // Mount an open streaming assistant row.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: "Hello".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let tail_id = cx.read(|cx| {
            transcript
                .read(cx)
                .built
                .rows
                .last()
                .expect("mounted assistant row")
                .id
                .clone()
        });

        // Reader is scrolled up with the window held at the open assistant row.
        transcript.update(cx, |t, _| {
            t.stuck = false;
            t.until = Some(tail_id.clone());
        });

        // A background TaskUpdate appends past `until` without closing the open assistant,
        // making `built.hidden()` true while the assistant row remains mounted at the tail.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::BackgroundTaskUpdate {
                    task_id: "bg-1".into(),
                    tool_use_id: Some("tu-bg".into()),
                    status: "completed".into(),
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let (rebuilds_before, struct_before, stream_before) = cx.read(|cx| {
            let t = transcript.read(cx);
            assert!(t.built.hidden());
            assert_eq!(t.built.rows.last().expect("tail row").id, tail_id);
            (
                t.built_at,
                model.read(cx).structural_rev(),
                model.read(cx).stream_rev(),
            )
        });

        // Later PartialText deltas must still grow the mounted assistant row via the fast path.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: " world".into(),
                        parent_id: None,
                    }),
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: "!".into(),
                        parent_id: None,
                    }),
                ],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before);
            assert_eq!(model.read(cx).stream_rev(), stream_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before);
            assert!(t.built.hidden());
            let last = t.built.rows.last().expect("tail row");
            assert_eq!(last.id, tail_id);
            match &last.body {
                Body::Assistant {
                    text, streaming, ..
                } => {
                    assert_eq!(text, "Hello world!");
                    assert!(streaming);
                }
                other => panic!("expected streaming assistant row, got {other:?}"),
            }
            let rendered = t
                .store
                .get(&tail_id)
                .expect("tail TextViewState synced")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "Hello world!");
        });
    }

    #[gpui::test]
    fn collapsed_thinking_skips_sync_until_opened_and_unchanged_rows_skip_re_escape(
        cx: &mut gpui::TestAppContext,
    ) {
        let root = std::env::temp_dir().join(format!("hl-sync-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.sync".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![
                SessionEvent::UserMessage {
                    text: "explain *markdown*".into(),
                    stage: None,
                    prompt_name: None,
                    client_message_id: None,
                    author: None,
                },
                SessionEvent::Thinking {
                    text: "deep *thought*".into(),
                    parent_id: None,
                },
                SessionEvent::AssistantText {
                    text: "Final answer".into(),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                },
            ],
            false,
        );
        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let ready = cx.new(|cx| Ready::new(model.clone(), ws, connection.clone(), io.clone(), cx));
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                ready,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        let (thinking_id, syncs_after_init) = cx.read(|cx| {
            let t = transcript.read(cx);
            let thinking_id = t
                .built
                .rows
                .iter()
                .find(|r| matches!(r.body, Body::Thinking { .. }))
                .expect("thinking row")
                .id
                .clone();
            // Collapsed thinking must NOT be synced into the markdown store.
            assert!(t.store.get(&format!("{thinking_id}#text")).is_none());
            // User + Assistant were synced (2 entries).
            assert_eq!(t.store_syncs, 2);
            (thinking_id, t.store_syncs)
        });

        // Rebuilding with unchanged content must skip re-escaping every existing row.
        transcript.update(cx, |t, cx| t.rebuild(cx));
        cx.read(|cx| {
            assert_eq!(transcript.read(cx).store_syncs, syncs_after_init);
        });

        // Opening the thinking block syncs only that thinking block.
        transcript.update(cx, |t, cx| t.toggle(&thinking_id, cx));
        cx.read(|cx| {
            let t = transcript.read(cx);
            assert_eq!(t.store_syncs, syncs_after_init + 1);
            let rendered = t
                .store
                .get(&format!("{thinking_id}#text"))
                .expect("thinking synced once opened")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "deep *thought*");
        });
    }

    #[gpui::test]
    fn lazy_file_card_diff_computes_on_first_lookup_and_hits_cache(cx: &mut gpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!("hl-diff-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.diff".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let edit_input = serde_json::json!({
            "file_path": "/repo/a.rs",
            "old_string": "old",
            "new_string": "new"
        })
        .to_string();
        let entry = restored(
            vec![
                SessionEvent::ToolUse {
                    id: "tu-hover".into(),
                    name: "Edit".into(),
                    input: edit_input,
                    parent_id: None,
                },
                SessionEvent::ToolResult {
                    tool_use_id: "tu-hover".into(),
                    content: "ok".into(),
                    is_error: false,
                    parent_id: None,
                },
            ],
            false,
        );
        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let ready = cx.new(|cx| Ready::new(model.clone(), ws, connection.clone(), io.clone(), cx));
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                ready,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        cx.read(|cx| {
            let t = transcript.read(cx);
            assert_eq!(t.diffs.borrow().computations(), 0);
            let weak = model.downgrade();
            let first = resolve_diff(&t.diffs, &weak, "tu-hover", cx).expect("computed diff");
            assert_eq!(t.diffs.borrow().computations(), 1);
            assert_eq!(first.additions, 1);
            assert_eq!(first.deletions, 1);

            let second = resolve_diff(&t.diffs, &weak, "tu-hover", cx).expect("cached diff");
            assert_eq!(t.diffs.borrow().computations(), 1);
            assert_eq!(second, first);
        });
    }
}
