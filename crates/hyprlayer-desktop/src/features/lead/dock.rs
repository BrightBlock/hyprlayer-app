//! `LeadDock.tsx` and `LeadSplit.tsx`: the board's Lead dock, its header and Remote Control, and
//! the expanded panel that slides over the board with the Lead's chat beside the Lead panel.

use std::cell::Cell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, AnyView, App, AppContext as _, Context,
    DragMoveEvent, EmptyView, Entity, Focusable as _, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Task,
    WeakEntity, Window, canvas, div, radians,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_core::models::{RuntimeEvent, UiRequest};
use hyprlayer_models::{HostStats, LeadQueueItem, LeadView};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{anchor, tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::chat::PastLead;
use super::harness;
use super::kept::Kept;
use super::phase::{DockEvent, DockPhase, QUICK};
use super::reviews::LeadReviews;
use super::state::{WIDTH_MIN, max_beside};
use super::threads::LeadThreads;
use crate::events::Topic;
use crate::features::scripts::Scripts;
use crate::features::session::model::SessionModel;
use crate::features::session::question::Question;
use crate::features::session::store;
use crate::features::session::tab::{LeadAtClear, SessionTab};
use crate::navigation::{LeadQueue, Navigation, Route};
use crate::query::{Query, fetch};
use crate::services::Services;
use crate::tabs::kinds;
use crate::tabs::tree::SESSION;

/// Where the open panel's top rests, in window px. Its top edge parts it from the board while it
/// slides; at rest that edge sits clipped under the title bar's, which GPUI doesn't zoom.
const REST_TOP: f32 = -1.0;
const DOCK_HEADER_H: f32 = 34.0;
const RELIST_EVERY: Duration = Duration::from_secs(1);
const RELISTS: usize = 10;

/// A note the Lead raised with `notify_user`, shown on the dock until dismissed or answered.
#[derive(Clone, Debug)]
pub struct Note {
    pub title: String,
    pub body: String,
}

struct Chat {
    workstream: String,
    view: AnyView,
    _observe: Subscription,
}

/// The dock's runtime state for the shown project; `state::Dock` holds what persists.
#[derive(Default)]
pub struct LeadDock {
    /// The project `phase` belongs to; another project starts from its saved state.
    project: Option<String>,
    pub phase: DockPhase,
    /// Each motion's id, so the next one starts from its beginning.
    motion: u64,
    fades_in: bool,
    /// How far the panel's top slides, in window px: the board's height less the docked dock's.
    rise: f32,
    settle: Option<Task<()>>,
    /// The panel's width and the pointer's x when an edge drag started.
    resize_from: Option<(f32, f32)>,
    /// The width an edge drag holds until release, which saves it (`useDraggedSize`).
    dragging: Option<f32>,
    /// The split row's width in css px, measured each prepaint; 0 until it lays out.
    split: Rc<Cell<f32>>,
    /// The board and docked Lead dock's heights in window px, measured each prepaint.
    pub(crate) board_height: Rc<Cell<f32>>,
    dock_height: Rc<Cell<f32>>,
    host_observe: Option<Subscription>,
    chat: Option<Chat>,
    past: Option<Chat>,
    question: Option<Entity<Question>>,
    notes: HashMap<String, Note>,
    remote_pending: bool,
    restart_pending: bool,
    focus_chat: bool,
    focus_ask: bool,
    /// The project a send from the dock landed for; it expands once the Lead has a session.
    pub expand_on_send: Option<String>,
    /// The Lead session the live list missed, and the re-reads chasing it.
    relist: Option<(String, Option<Task<()>>)>,
}

struct ResizeLead;

impl LeadDock {
    pub fn note(&self, workstream: Option<&str>) -> Option<&Note> {
        self.notes.get(workstream?)
    }

    pub fn clear_note(&mut self, workstream: Option<&str>) {
        if let Some(ws) = workstream {
            self.notes.remove(ws);
        }
    }

    pub(super) fn mounted(&self) -> bool {
        matches!(self.phase, DockPhase::Open | DockPhase::Fading)
    }
}

/// Shell state synced into `LeadDockView` without reading `Navigation` in `new()`.
#[derive(Clone, Default, PartialEq)]
pub struct LeadDockProps {
    pub project: Option<String>,
    pub lead_panel_hidden: bool,
    pub lead_state: super::state::Dock,
    pub past: Option<PastLead>,
}

/// Dedicated GPUI view entity for the board's Lead dock; owns `HostPoll` (3s poll), `lead_queue`,
/// `lead_ask`, and dock animation/resize state so its updates stay scoped here.
pub struct LeadDockView {
    pub(super) nav: WeakEntity<Navigation>,
    pub(super) services: Services,
    pub(super) leads: Entity<Query<(), Vec<LeadView>>>,
    scripts: Entity<Scripts>,
    pub(crate) dock: LeadDock,
    pub(super) lead_queue: Option<(String, LeadQueue, Subscription)>,
    kept_queues: Kept<Vec<LeadQueueItem>>,
    pub(super) lead_asks: HashMap<(String, String), Entity<super::LeadAsk>>,
    pub(crate) threads: Entity<LeadThreads>,
    pub(super) props: LeadDockProps,
    pub(super) panel_scroll: gpui::ScrollHandle,
    sync_signal: Entity<()>,
    renders: u64,
    _subscriptions: Vec<Subscription>,
}

/// Sibling overlay view mounted above the board while the Lead dock is open/animating.
pub struct LeadDockOverlay {
    dock: Entity<LeadDockView>,
    _observe: Subscription,
}

impl LeadDockOverlay {
    pub(crate) fn new(dock: Entity<LeadDockView>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&dock, |_, _, cx| cx.notify());
        Self {
            dock,
            _observe: observe,
        }
    }
}

impl Render for LeadDockOverlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.dock.update(cx, |d, cx| d.render_overlay(cx));
        match overlay {
            Some(el) => el,
            None => div().absolute().size_0().into_any_element(),
        }
    }
}

/// `--ease-std`'s fast start and long settle.
fn ease_std(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// `--ease-in`.
fn ease_in(t: f32) -> f32 {
    t * t
}

/// `formatCompactAge`.
use crate::format::compact_age;

/// `latestReply`: the newest top-level assistant text, on one line.
fn latest_reply(model: &SessionModel) -> Option<String> {
    model
        .entry()?
        .view
        .items
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            ItemKind::Assistant {
                text,
                parent_id: None,
                ..
            } if !text.trim().is_empty() => {
                Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
            }
            _ => None,
        })
}

/// `LeadMark`: the lambda in a ring.
pub fn lead_mark(size: f32, t: Tokens) -> impl IntoElement {
    div()
        .size(zpx(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.ink)
        .text_color(t.ink)
        .child(icon(Key::Lead, Size::Xs))
}

/// `Spinner`: turned by the renderer, so a working Lead never re-renders the shell per frame.
fn spinner(t: Tokens) -> impl IntoElement {
    hyprlayer_ui::icon::spinner_with_stroke(Size::Xs, "1.5", t.ink_dim)
}

#[derive(Default, serde::Serialize)]
pub(super) struct HeaderText {
    summary: Option<String>,
    reply: Option<String>,
    age: Option<String>,
}

/// "Lead: <reply> · 3m", the summary in its place once the server has one.
fn header_line(line: &HeaderText, t: Tokens) -> StyledText {
    let Some(reply) = &line.reply else {
        return StyledText::new("No replies yet");
    };
    let dim = HighlightStyle {
        color: Some(t.ink_4),
        ..Default::default()
    };
    let mut text = String::new();
    let mut marks = Vec::new();
    match &line.summary {
        Some(summary) => text.push_str(summary),
        None => {
            text.push_str("Lead:");
            marks.push((0..text.len(), dim));
            text.push(' ');
            text.push_str(reply);
        }
    }
    if let Some(age) = &line.age {
        let from = text.len();
        text.push_str(&format!(" · {age}"));
        marks.push((from..text.len(), dim));
    }
    StyledText::new(text).with_highlights(marks)
}

use hyprlayer_ui::button::small_icon_button as icon_button;

impl LeadDockView {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        leads: Entity<Query<(), Vec<LeadView>>>,
        scripts: Entity<Scripts>,
        reviews: Entity<LeadReviews>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let threads = {
            let (nav, services) = (nav.clone(), services.clone());
            cx.new(|cx| LeadThreads::new(nav, services, reviews, cx))
        };
        let sync_signal = cx.new(|_| ());
        let subscriptions = vec![
            cx.observe_in(&sync_signal, window, |this, _, window, cx| {
                this.sync_lead_state(window, cx);
                cx.notify();
            }),
            cx.observe_in(&leads, window, |this, _, window, cx| {
                this.sync_lead_state(window, cx);
                cx.notify();
            }),
            cx.observe_in(&services.sessions, window, |this, _, window, cx| {
                this.sync_lead_state(window, cx);
                cx.notify();
            }),
            cx.observe_in(&services.workstreams, window, |this, _, window, cx| {
                this.sync_lead_state(window, cx);
                cx.notify();
            }),
            cx.observe(&services.ptys, |_, _, cx| cx.notify()),
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&threads, |_, _, cx| cx.notify()),
        ];
        Self {
            nav,
            services,
            leads,
            scripts,
            threads,
            dock: LeadDock::default(),
            lead_queue: None,
            kept_queues: Kept::default(),
            lead_asks: HashMap::new(),
            props: LeadDockProps::default(),
            panel_scroll: gpui::ScrollHandle::new(),
            sync_signal,
            renders: 0,
            _subscriptions: subscriptions,
        }
    }

    fn poke_sync(&self, cx: &mut Context<Self>) {
        self.sync_signal.update(cx, |_, cx| cx.notify());
    }

    pub(crate) fn scroll_panel_to(&self, anchor: &str) {
        match anchor {
            "lead-panel-host" => self.panel_scroll.scroll_to_bottom(),
            "lead-panel-running" => self.panel_scroll.set_offset(gpui::Point::default()),
            _ => {}
        }
    }

    fn ask_key(&self, project: &str, cx: &App) -> (String, String) {
        (
            self.services.connection.read(cx).target().name(),
            project.to_string(),
        )
    }

    pub(super) fn ask_for(&self, project: &str, cx: &App) -> Option<Entity<super::LeadAsk>> {
        self.lead_asks.get(&self.ask_key(project, cx)).cloned()
    }

    pub(super) fn shown_ask(&self, cx: &App) -> Option<Entity<super::LeadAsk>> {
        let project = self.props.project.as_deref()?;
        self.lead_for(project, cx)?;
        self.ask_for(project, cx)
            .filter(|_| self.dock.phase.rest() == DockPhase::Closed)
    }

    pub(super) fn ensure_lead_ask(
        &mut self,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<super::LeadAsk> {
        let key = self.ask_key(project, cx);
        if let Some(ask) = self.lead_asks.get(&key) {
            return ask.clone();
        }
        let (dock, path) = (cx.weak_entity(), project.to_string());
        let ask = cx.new(|cx| super::LeadAsk::new(dock, path, window, cx));
        self.lead_asks.insert(key, ask.clone());
        ask
    }

    pub(super) fn sync_lead_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_host_poll(cx);
        let Some(project) = self.props.project.clone() else {
            return;
        };
        let Some(lead) = self.lead_for(&project, cx) else {
            return;
        };
        self.follow_lead(&lead, window, cx);
        self.follow_past(&lead, window, cx);
        self.sync_lead_phase(&project, &lead, cx);
        self.expand_after_send(&project, &lead, window, cx);
        self.follow_lead_question(cx);
        let ask = self.ensure_lead_ask(&project, window, cx);
        let input = ask.read(cx).input.read(cx).focus_handle(cx);
        // WHY: an open dock covers its ask bar, so the keyboard can't stay there.
        self.dock.focus_chat |= self.dock.phase == DockPhase::Open && input.is_focused(window);
        if std::mem::take(&mut self.dock.focus_ask) {
            window.defer(cx, move |window, cx| input.focus(window, cx));
        }
        self.sync_host_poll(cx);
        self.take_ask(&project, window, cx);
        self.focus_chat_if_ready(window, cx);
    }

    fn take_ask(&mut self, project: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock.phase != DockPhase::Open || self.props.past.is_some() {
            return;
        }
        let composer = (self.lead_for(project, cx))
            .and_then(|lead| self.chat_tab(&lead))
            .and_then(|tab| tab.read(cx).composer(cx));
        if let Some((composer, ask)) = composer.zip(self.ask_for(project, cx))
            && let Some(text) = ask.update(cx, |a, cx| a.take(window, cx))
        {
            composer.update(cx, |c, cx| c.append(&text, window, cx));
        }
    }

    fn sync_host_poll(&mut self, cx: &mut Context<Self>) {
        let board_panel = self
            .props
            .project
            .as_deref()
            .is_some_and(|p| self.lead_for(p, cx).is_some())
            && self.dock.mounted()
            && !self.props.lead_panel_hidden;
        if board_panel {
            self.ensure_host_poll(cx);
        } else {
            self.stop_host_poll(cx);
        }
    }

    fn focus_chat_if_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // WHY: until a past Lead's chat is built, the shown one is the chat being left.
        let shown = self.dock.past.is_some() == self.props.past.is_some();
        if self.dock.focus_chat
            && shown
            && self.dock.phase == DockPhase::Open
            && let Some(chat) = self.shown_chat().map(|c| c.view.clone())
            && let Some(kind) = kinds::get(SESSION, cx)
        {
            // WHY: a chat has no composer until its session is read, and it takes the keyboard then.
            self.dock.focus_chat = !kind.focus(&chat, window, cx);
        }
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    pub(crate) fn board_height(&self) -> Rc<Cell<f32>> {
        self.dock.board_height.clone()
    }

    pub(crate) fn docked_height(&self) -> Rc<Cell<f32>> {
        self.dock.dock_height.clone()
    }

    pub(crate) fn reading(&self, project: &str, cx: &App) -> Option<String> {
        (self.threads.read(cx).reading(project))
            .filter(|_| self.dock.phase == DockPhase::Open)
            .map(str::to_string)
    }

    pub(crate) fn phase(&self) -> DockPhase {
        self.dock.phase
    }

    pub(crate) fn sync(&mut self, props: LeadDockProps, cx: &mut Context<Self>) {
        if self.props != props {
            let left = self.props.project != props.project;
            if self.props.past != props.past {
                self.dock.past = None;
            }
            self.props = props;
            if left {
                self.finish_motion(cx);
                self.dock.project = None;
            }
            if let Some(project) = self.props.project.clone()
                && let Some(lead) = self.lead_for(&project, cx)
            {
                self.sync_lead_phase(&project, &lead, cx);
            }
            if self.props.lead_panel_hidden || !self.dock.mounted() {
                self.stop_host_poll(cx);
            }
            self.poke_sync(cx);
            cx.notify();
        }
    }

    /// Follows the shown project's lead queue, replacing any previous queue observer cleanly.
    pub(crate) fn follow_project(&mut self, project: Option<&str>, cx: &mut Context<Self>) {
        self.stop_host_poll(cx);
        (self.threads).update(cx, |threads, cx| threads.follow_project(project, cx));
        if (self.lead_queue.as_ref()).is_some_and(|(p, _, _)| Some(p.as_str()) == project) {
            return;
        }
        let (connection, io) = (self.services.connection.clone(), self.services.io.clone());
        if let Some((left, queue, _)) = self.lead_queue.take() {
            (self.kept_queues).keep(&left, &queue, &connection, cx);
        }
        let Some(path) = project.map(str::to_string) else {
            return;
        };
        let last = self.kept_queues.of(&path, &connection, cx);
        let read =
            fetch(|c: Arc<RpcClient>, path: String| async move { c.list_lead_queue(path).await });
        let scope_path = path.clone();
        let queue = cx.new(|cx| {
            let mut queue = Query::new(path.clone(), &[Topic::LeadQueue], read, connection, io, cx)
                .with_scope(crate::events::for_project(scope_path));
            queue.seed(last);
            queue
        });
        let observed = cx.observe(&queue, |_, _, cx| cx.notify());
        self.lead_queue = Some((path, queue, observed));
    }

    pub(super) fn lead_for(&self, project: &str, cx: &App) -> Option<LeadView> {
        super::lead_for(&self.leads, project, cx)
    }

    pub(super) fn project_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        self.services.project_workstreams(project, cx)
    }

    fn shown_chat(&self) -> Option<&Chat> {
        self.dock.past.as_ref().or(self.dock.chat.as_ref())
    }

    pub(crate) fn attend(&mut self, chat: bool, cx: &mut Context<Self>) {
        self.threads.update(cx, |threads, cx| threads.close(cx));
        self.dock.focus_chat = chat;
        self.dock.focus_ask = !chat;
        self.poke_sync(cx);
    }

    pub(crate) fn lead_main_view(&self, ws: &str) -> Option<AnyView> {
        let chat = self.shown_chat()?;
        (chat.workstream == ws).then(|| chat.view.clone())
    }

    pub(crate) fn lead_asking(&self, cx: &App) -> bool {
        self.dock.question.is_some()
            || self.lead_model(cx).is_some_and(|m| {
                m.read(cx)
                    .entry()
                    .is_some_and(|e| e.view.pending_question.is_some())
            })
    }

    /// The saved state rules a project shown afresh; a change from elsewhere jumps without motion.
    fn sync_lead_phase(&mut self, project: &str, lead: &LeadView, cx: &App) {
        let saved = self.props.lead_state.expanded.contains(project)
            && (self.props.past.is_some()
                || lead.session_id.is_some()
                || self.shows_emptied(lead, cx));
        if self.dock.project.as_deref() != Some(project) {
            self.dock.project = Some(project.to_string());
            self.dock.phase = if saved {
                DockPhase::Open
            } else {
                DockPhase::Closed
            };
            self.dock.fades_in = false;
            self.dock.settle = None;
            return;
        }
        let event = if saved {
            DockEvent::Restored
        } else {
            DockEvent::Dropped
        };
        let next = self.dock.phase.next(event);
        self.dock.focus_ask |= next != self.dock.phase && lead.session_id.is_none();
        self.dock.phase = next;
    }

    fn chat_tab(&self, lead: &LeadView) -> Option<Entity<SessionTab>> {
        let chat = self.dock.chat.as_ref()?;
        let here = lead.workstream_id.as_ref() == Some(&chat.workstream);
        here.then(|| SessionTab::of(&chat.view)).flatten()
    }

    pub(super) fn shows_emptied(&self, lead: &LeadView, cx: &App) -> bool {
        self.chat_tab(lead).is_some_and(|tab| {
            let tab = tab.read(cx);
            tab.emptied_lead() || tab.is_clearing(lead)
        })
    }

    /// The board stopped showing the dock's project mid-motion: the motion lands at once, as its
    /// settle would, so the dock is back at rest whenever the board shows again.
    fn finish_motion(&mut self, cx: &mut Context<Self>) {
        let rest = self.dock.phase.rest();
        if rest == self.dock.phase {
            return;
        }
        self.dock.phase = rest;
        self.dock.settle = None;
        self.dock.motion += 1;
        if let Some(project) = self
            .dock
            .project
            .clone()
            .filter(|_| rest == DockPhase::Closed)
        {
            self.props.lead_state.set_expanded(&project, false);
            let nav = self.nav.clone();
            cx.defer(move |cx| {
                let _ = nav.update(cx, |n, cx| n.fold_lead(&project, cx));
            });
        }
        self.sync_host_poll(cx);
    }

    /// A send for another project is dropped; one whose Lead has no session yet waits for it.
    fn expand_after_send(
        &mut self,
        project: &str,
        lead: &LeadView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock.expand_on_send.take_if(|p| p != project);
        if self.dock.expand_on_send.is_some() && lead.session_id.is_some() {
            // WHY: the tour cancels on `LeadMessaged`, which gpui delivers after this update, so take it only then.
            cx.defer_in(window, |this, window, cx| {
                let pending = this.dock.expand_on_send.take();
                if pending.is_some() && pending == this.props.project {
                    this.lead_go(DockEvent::Expand, window, cx);
                }
            });
        }
    }

    /// Expands the chat as the header's chevron does; an already open chat takes focus instead.
    pub(crate) fn open_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.threads.update(cx, |threads, cx| threads.close(cx));
        if self.dock.phase == DockPhase::Open {
            return self.focus_chat(window, cx);
        }
        self.lead_go(DockEvent::Expand, window, cx);
    }

    pub(crate) fn focus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.focus_chat = true;
        self.focus_chat_if_ready(window, cx);
    }

    pub(crate) fn focus_ask(&mut self, project: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.threads.update(cx, |threads, cx| threads.close(cx));
        if matches!(self.dock.phase, DockPhase::Fading | DockPhase::Shrinking) {
            self.finish_motion(cx);
        }
        self.dock.focus_chat = false;
        self.dock.focus_ask = false;
        let ask = self.ensure_lead_ask(project, window, cx);
        ask.read(cx)
            .input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    /// Board height less the docked dock's: where the sliding panel's top starts or ends.
    fn measure_rise(&self) -> f32 {
        (self.dock.board_height.get() - self.dock.dock_height.get()).max(0.0)
    }

    pub fn lead_go(&mut self, event: DockEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A settle lands the motion of the project the phase belongs to, shown or not.
        let project = match event {
            DockEvent::Settled => self.dock.project.clone(),
            _ => self.props.project.clone(),
        };
        let Some(project) = project else {
            return;
        };
        let lead = self.lead_for(&project, cx);
        if lead.is_none() && event != DockEvent::Settled {
            return;
        }
        let (from, next) = (self.dock.phase, self.dock.phase.next(event));
        if next == from {
            return;
        }
        if matches!(next, DockPhase::Growing | DockPhase::Shrinking) {
            self.dock.rise = self.measure_rise();
        }
        let mut notify_nav = (from == DockPhase::Closed) != (next == DockPhase::Closed);
        let mut persist_expanded: Option<bool> = None;
        let mut focus_nav = false;
        if next == DockPhase::Growing {
            self.props.lead_state.set_expanded(&project, true);
            persist_expanded = Some(true);
            self.dock.focus_chat = true;
            notify_nav = true;
        }
        if from == DockPhase::Shrinking && next == DockPhase::Closed {
            self.props.lead_state.set_expanded(&project, false);
            persist_expanded = Some(false);
            focus_nav = true;
            notify_nav = true;
        }
        self.dock.phase = next;
        self.dock.fades_in = next == DockPhase::Open;
        self.dock.motion += 1;
        if next == DockPhase::Closed {
            self.poke_sync(cx);
        }
        self.sync_host_poll(cx);
        self.take_ask(&project, window, cx);
        self.focus_chat_if_ready(window, cx);
        self.dock.settle = next.motion().map(|wait| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.lead_go(DockEvent::Settled, window, cx)
                });
            })
        });
        if notify_nav || persist_expanded.is_some() || focus_nav {
            let nav = self.nav.clone();
            let project = project.clone();
            window.defer(cx, move |window, cx| {
                let _ = nav.update(cx, |n, cx| {
                    match persist_expanded {
                        Some(true) => {
                            n.state.lead.set_expanded(&project, true);
                            n.save();
                        }
                        Some(false) => {
                            n.fold_lead(&project, cx);
                            n.lead_return = false;
                        }
                        None => {}
                    }
                    if focus_nav {
                        gpui::Focusable::focus_handle(n, cx).focus(window, cx);
                    }
                    if notify_nav {
                        cx.notify();
                    }
                });
            });
        }
        cx.notify();
    }

    fn follow_lead(&mut self, lead: &LeadView, window: &mut Window, cx: &mut Context<Self>) {
        let listed = lead.session_id.as_ref().is_none_or(|session| {
            let rows = self.services.sessions.read(cx).current(cx);
            let listed = rows.is_some_and(|r| r.iter().any(|a| a.session.id == *session));
            self.relist(session, listed, cx);
            listed
        });
        let can_build = listed || self.services.sessions.read(cx).current(cx).is_some();
        let view = (self.nav)
            .update(cx, |n, cx| n.lead_chat(lead, can_build, window, cx))
            .ok()
            .flatten();
        let folded = self.dock.phase == DockPhase::Closed && lead.session_id.is_none();
        let view = view.filter(|view| {
            !folded || SessionTab::of(view).is_some_and(|tab| tab.read(cx).holds_draft(cx))
        });
        let shown = self.dock.chat.as_ref().map(|c| &c.view);
        if shown != view.as_ref() {
            let ws = lead.workstream_id.clone();
            self.dock.chat = ws
                .zip(view)
                .and_then(|(ws, view)| self.watch_chat(ws, view, window, cx));
        }
    }

    fn follow_past(&mut self, lead: &LeadView, window: &mut Window, cx: &mut Context<Self>) {
        let past = self.props.past.clone();
        if past
            .as_ref()
            .is_some_and(|p| lead.session_id.as_ref() == Some(&p.session))
        {
            let nav = self.nav.clone();
            cx.defer(move |cx| {
                let _ = nav.update(cx, |n, cx| {
                    n.read_past_lead(None, cx);
                    cx.notify();
                });
            });
            return;
        }
        let view = past.as_ref().and_then(|_| {
            (self.nav)
                .update(cx, |n, cx| n.past_lead_view(window, cx))
                .ok()
                .flatten()
        });
        if self.dock.past.as_ref().map(|c| &c.view) != view.as_ref() {
            self.dock.past = past
                .zip(view)
                .and_then(|(p, view)| self.watch_chat(p.workstream, view, window, cx));
        }
    }

    fn watch_chat(
        &mut self,
        workstream: String,
        view: AnyView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Chat> {
        let entity = SessionTab::of(&view)?;
        let mut emptied = entity.read(cx).emptied_lead();
        let observe = cx.observe_in(&entity, window, move |this, tab, window, cx| {
            this.follow_lead_question(cx);
            this.focus_chat_if_ready(window, cx);
            let now = tab.read(cx).emptied_lead();
            if std::mem::replace(&mut emptied, now) != now {
                this.poke_sync(cx);
            }
            cx.notify();
        });
        Some(Chat {
            workstream,
            view,
            _observe: observe,
        })
    }

    /// The live list missed a running Lead in 2 of 9 E2E runs, likely a read landing before its
    /// registration with no later event to re-read it, so a missed session is re-read for a while.
    fn relist(&mut self, session: &str, listed: bool, cx: &mut Context<Self>) {
        match &mut self.dock.relist {
            Some((id, task)) if id == session => {
                if listed {
                    *task = None;
                }
            }
            _ if listed => {}
            _ => {
                let sessions = self.services.sessions.downgrade();
                let task = cx.spawn(async move |_, cx| {
                    for _ in 0..RELISTS {
                        cx.background_executor().timer(RELIST_EVERY).await;
                        if sessions.update(cx, |q, cx| q.invalidate(cx)).is_err() {
                            return;
                        }
                    }
                });
                self.dock.relist = Some((session.to_string(), Some(task)));
            }
        }
    }

    pub(crate) fn lead_model(&self, cx: &App) -> Option<Entity<SessionModel>> {
        let chat = self.dock.chat.as_ref()?;
        SessionTab::of(&chat.view)?.read(cx).model().cloned()
    }

    pub fn lead_reply(&self, cx: &App) -> Option<String> {
        latest_reply(self.lead_model(cx)?.read(cx))
    }

    pub(super) fn shown_reply(&self, cx: &App) -> Option<String> {
        let shown = SessionTab::of(&self.shown_chat()?.view)?;
        latest_reply(shown.read(cx).model()?.read(cx))
    }

    /// `isWorking` from the open model, else the listed row's flag.
    fn lead_working(&self, lead: &LeadView, cx: &App) -> bool {
        let row = || {
            let session = lead.session_id.as_deref()?;
            let rows = self.services.sessions.read(cx).current(cx)?;
            rows.iter()
                .find(|a| a.session.id == session)
                .map(|a| a.session.working)
        };
        match self.lead_model(cx) {
            Some(model) => model
                .read(cx)
                .entry()
                .is_some_and(|e| store::is_working(&e.view)),
            None => row().unwrap_or(false),
        }
    }

    fn lead_last_active(&self, lead: &LeadView, cx: &App) -> Option<f64> {
        let session = lead.session_id.as_deref()?;
        let rows = self.services.sessions.read(cx).current(cx)?;
        rows.iter()
            .find(|a| a.session.id == session)
            .and_then(|a| a.session.last_active_at)
    }

    /// The docked ask: the Lead's open question, one card per request.
    fn follow_lead_question(&mut self, cx: &mut Context<Self>) {
        let model = self.lead_model(cx);
        let pending = model
            .as_ref()
            .and_then(|m| m.read(cx).entry()?.view.pending_question.clone());
        match (pending, model) {
            (Some(p), Some(model))
                if self
                    .dock
                    .question
                    .as_ref()
                    .map(|q| q.read(cx).request_id().to_string())
                    != Some(p.request_id.clone()) =>
            {
                self.dock.question = Some(cx.new(|cx| Question::new(model, p, cx)));
            }
            (None, _) => self.dock.question = None,
            _ => {}
        }
    }

    /// `leadNoteBridge`: only a Lead's `notify_user` reaches its dock.
    pub fn follow_lead_note(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        if let RuntimeEvent::UiRequested {
            request:
                UiRequest::Notify {
                    workstream_id,
                    title,
                    body,
                    from_lead: true,
                    ..
                },
        } = event
        {
            let note = Note {
                title: title.clone(),
                body: body.clone(),
            };
            self.dock.notes.insert(workstream_id.clone(), note);
            cx.notify();
        }
    }

    fn past_shown(&self, expanded: bool) -> bool {
        expanded && self.dock.past.is_some()
    }

    fn at_clear(&self, lead: &LeadView, expanded: bool, cx: &App) -> Option<LeadAtClear> {
        let tab = self.chat_tab(lead).filter(|_| !self.past_shown(expanded))?;
        tab.read(cx).lead_at_clear().cloned()
    }

    pub(super) fn header_text(&self, lead: &LeadView, expanded: bool, cx: &App) -> HeaderText {
        if self.past_shown(expanded) {
            return HeaderText {
                reply: self.shown_reply(cx),
                ..Default::default()
            };
        }
        let at_clear = self.at_clear(lead, expanded, cx);
        let lead = at_clear.as_ref().map_or(lead, |held| &held.view);
        let sits = (self.chat_tab(lead))
            .is_some_and(|tab| tab.read(cx).session_id() == lead.session_id.as_deref());
        let last_active = match &at_clear {
            Some(held) => held.last_active,
            None => self.lead_last_active(lead, cx),
        };
        let reply = self.lead_reply(cx).filter(|_| sits);
        let aged = reply.is_some() && !self.lead_working(lead, cx);
        HeaderText {
            summary: lead.summary.clone(),
            age: last_active.filter(|_| aged).map(compact_age),
            reply,
        }
    }

    fn header(&self, lead: &LeadView, expanded: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let line = header_line(&self.header_text(lead, expanded, cx), t);
        let at_clear = self.at_clear(lead, expanded, cx);
        let lead = at_clear.as_ref().map_or(lead, |held| &held.view);
        let started = lead.session_id.is_some();
        let opens = started || expanded || self.shows_emptied(lead, cx);
        let event = if expanded {
            DockEvent::Minimize
        } else {
            DockEvent::Expand
        };
        let working = !self.past_shown(expanded) && self.lead_working(lead, cx);
        let prefix = if expanded {
            "lead-dock-panel"
        } else {
            "lead-dock"
        };
        let title = div()
            .id(SharedString::from(format!("{prefix}-title")))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .when(opens, |el| {
                el.cursor_pointer().on_click(
                    cx.listener(move |this, _, window, cx| this.lead_go(event, window, cx)),
                )
            })
            .child(lead_mark(18.0, t))
            .child(
                div()
                    .flex_none()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Lead Engineer"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(line),
            )
            .children(working.then(|| spinner(t)));
        let turned = !expanded || self.dock.phase == DockPhase::Shrinking;
        let chevron = opens.then(|| {
            let id = if expanded {
                "lead-dock-minimize"
            } else {
                "lead-dock-expand"
            };
            let el = div()
                .id(id)
                .relative()
                .size(zpx(24.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                .on_click(cx.listener(move |this, _, window, cx| this.lead_go(event, window, cx)))
                .child(icon(Key::ChevronDown, Size::Xs).rotate(radians(if turned {
                    PI
                } else {
                    0.0
                })));
            let el = if expanded { el } else { anchor(id, el, cx) };
            tracked(id, el)
        });
        let row = div()
            .relative()
            .h(match expanded {
                true => hyprlayer_ui::rows::header_height(),
                false => zpx(DOCK_HEADER_H),
            })
            .when(expanded, |el| el.border_b_1().border_color(t.edge))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pr(zpx(6.0))
            .pl(zpx(24.0))
            .child(title)
            .children((expanded && started).then(|| self.restart_button(cx)))
            .children(self.remote_control(lead, prefix, cx))
            .children(chevron);
        let header_id = if expanded {
            "lead-dock-panel-header"
        } else {
            "lead-dock-header"
        };
        tracked(header_id, anchor(header_id, row, cx)).into_any_element()
    }

    /// `RemoteControl`: Open in Claude and Copy link while a link exists, then the toggle.
    fn remote_control(
        &self,
        lead: &LeadView,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = tokens(cx);
        let toggle_id = if prefix == "lead-dock-panel" {
            "lead-dock-panel-remote"
        } else {
            "lead-dock-remote"
        };
        let (actions, button) = match harness::remote_control_dock(lead) {
            harness::RemoteControlDock::Hidden => return None,
            harness::RemoteControlDock::Unavailable { tooltip } => {
                let button = div()
                    .id(toggle_id)
                    .relative()
                    .size(zpx(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .text_color(t.ink_dim)
                    .opacity(0.4)
                    .cursor_default()
                    .tooltip(tip(tooltip))
                    .child(icon(Key::LeadLocal, Size::Xs));
                (None, button)
            }
            harness::RemoteControlDock::Toggle { on, url, .. } => {
                let link = url.filter(|_| on);
                let link_shown = link.is_some();
                let pending = self.dock.remote_pending;
                let actions = link.map(|url| {
                    let (title, open_url, copy_url) = (url.clone(), url.clone(), url);
                    let open_id = format!("{prefix}-open");
                    let copy_id = format!("{prefix}-copy");
                    [
                        tracked(
                            open_id.clone(),
                            div()
                                .id(SharedString::from(open_id))
                                .relative()
                                .flex_none()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .cursor_pointer()
                                .hover(move |s| s.text_color(t.ink).underline())
                                .tooltip(tip(title))
                                .on_click(move |_, _, cx| {
                                    crate::effects::open_link(open_url.clone(), cx)
                                })
                                .child("Open in Claude"),
                        )
                        .into_any_element(),
                        tracked(
                            copy_id.clone(),
                            icon_button(copy_id, false, Ground::Panel, cx)
                                .tooltip(tip("Copy link"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_remote_link(copy_url.clone(), cx)
                                }))
                                .child(icon(Key::Copy, Size::Xs)),
                        )
                        .into_any_element(),
                    ]
                });
                let title = match (on, link_shown) {
                    (false, _) => "Turn on Remote Control to reach this Lead from the Claude app",
                    (true, true) => "Remote Control is on. Click to turn it off.",
                    (true, false) => {
                        "Remote Control is on. The Claude app link appears when the Lead is running. Click to turn it off."
                    }
                };
                let button = icon_button(toggle_id, on, Ground::Panel, cx)
                    .tooltip(tip(title))
                    .when(pending, |el| {
                        el.opacity(0.5).cursor_default().child(spinner(t))
                    })
                    .when(!pending, |el| {
                        let glyph = if on { Key::LeadRemote } else { Key::LeadLocal };
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_remote_control(!on, cx)),
                        )
                        .child(icon(glyph, Size::Xs))
                    });
                (actions, button)
            }
        };
        let toggle = tracked(toggle_id, anchor(toggle_id, button, cx));
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .children(actions.into_iter().flatten())
                .child(toggle)
                .into_any_element(),
        )
    }

    fn restart_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = "lead-dock-panel-restart";
        let pending = self.dock.restart_pending;
        tracked(
            id,
            icon_button(id, false, Ground::Panel, cx)
                .tooltip(tip(
                    "Restart the Lead in its own conversation. A turn in progress finishes first.",
                ))
                .when(pending, |el| {
                    el.opacity(0.5).cursor_default().child(spinner(t))
                })
                .when(!pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.ask_lead_restart(cx)))
                        .child(icon(Key::Retry, Size::Xs))
                }),
        )
        .into_any_element()
    }

    pub fn ask_lead_restart(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.props.project.clone() else {
            return;
        };
        self.dock.restart_pending = true;
        cx.notify();
        let path = project.clone();
        self.services.call(
            move |c| async move {
                if !c.server_features().lead_restart {
                    return Err(AppError::server_unavailable_with(
                        "This Hyprlayer server can't restart the Lead.",
                        "Update it from the Hyprlayer server panel.",
                    )
                    .into());
                }
                // server-compat: gated on lead_restart
                c.restart_lead(project).await
            },
            move |this: &mut Self, result, cx| {
                this.dock.restart_pending = false;
                this.leads.update(cx, |q, cx| q.invalidate(cx));
                let ws = this.lead_for(&path, cx).and_then(|l| l.workstream_id);
                match &result {
                    Ok(true) => this.dock.clear_note(ws.as_deref()),
                    Err(e) => {
                        if let Some(ws) = ws {
                            let body = match &e.remedy {
                                Some(remedy) => format!("{} {remedy}", e.message),
                                None => e.message.clone(),
                            };
                            this.dock.notes.insert(
                                ws,
                                Note {
                                    title: "Lead couldn't relaunch".into(),
                                    body,
                                },
                            );
                        }
                    }
                    Ok(false) => {}
                }
                let _ = this.nav.update(cx, |n, cx| match result {
                    Ok(true) => n.note("Lead restarted", cx),
                    Ok(false) => n.note("The Lead restarts once its turn ends", cx),
                    Err(e) => {
                        let err = crate::error::UiError {
                            message: format!("Couldn't restart the Lead: {}", e.message),
                            ..e
                        };
                        n.fail(&err, cx)
                    }
                });
                cx.notify();
            },
            cx,
        );
    }

    pub fn toggle_remote_control(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(project) = self.props.project.clone() else {
            return;
        };
        if !self.lead_for(&project, cx).is_some_and(|lead| {
            matches!(
                harness::remote_control_dock(&lead),
                harness::RemoteControlDock::Toggle { .. }
            )
        }) {
            return;
        }
        self.dock.remote_pending = true;
        cx.notify();
        self.services.call(
            move |c| async move { c.set_lead_remote_control(project, enabled).await },
            move |this: &mut Self, result, cx| {
                this.dock.remote_pending = false;
                this.leads.update(cx, |q, cx| q.invalidate(cx));
                if let Err(e) = result {
                    let verb = if enabled { "on" } else { "off" };
                    let err = crate::error::UiError {
                        message: format!("Couldn't turn Remote Control {verb}: {}", e.message),
                        ..e
                    };
                    let _ = this.nav.update(cx, |n, cx| n.fail(&err, cx));
                }
                cx.notify();
            },
            cx,
        );
    }

    pub fn copy_remote_link(&mut self, url: String, cx: &mut Context<Self>) {
        match crate::effects::try_run(crate::effects::Effect::Copy { text: url }, cx) {
            Ok(()) => {
                let _ = self
                    .nav
                    .update(cx, |n, cx| n.note("Remote Control link copied", cx));
            }
            Err(e) => log::warn!("{e}"),
        }
    }

    fn note_strip(
        &self,
        workstream: Option<&str>,
        ground: Ground,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let note = self.dock.note(workstream)?.clone();
        let ws = workstream.map(str::to_string);
        let t = tokens(cx);
        Some(
            tracked(
                "lead-note",
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .border_b_1()
                    .border_color(t.edge_2)
                    .py(zpx(8.0))
                    .pr(zpx(8.0))
                    .pl(zpx(14.0))
                    .child(div().size(zpx(7.0)).flex_none().rounded_full().bg(t.warn))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .typed(Type::Body)
                            .text_color(t.ink_2)
                            .child(
                                StyledText::new(format!("{} {}", note.title, note.body))
                                    .with_highlights([(
                                        0..note.title.len(),
                                        HighlightStyle {
                                            color: Some(t.ink),
                                            font_weight: Some(FontWeight::SEMIBOLD),
                                            ..Default::default()
                                        },
                                    )]),
                            ),
                    )
                    .child(
                        icon_button("lead-note-dismiss", false, ground, cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dock.clear_note(ws.as_deref());
                                cx.notify();
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ),
            )
            .into_any_element(),
        )
    }

    /// The docked dock: its header, the Lead's question, and the ask bar.
    fn render_dock(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let project = self.props.project.as_deref()?;
        let lead = self.lead_for(project, cx)?;
        let t = tokens(cx);
        let ask = self.ask_for(project, cx)?;
        let focused =
            gpui::Focusable::focus_handle(ask.read(cx).input.read(cx), cx).is_focused(window);
        let header = self.header(&lead, false, cx);
        let note = self.note_strip(lead.workstream_id.as_deref(), Ground::Surface, cx);
        let question = self.dock.question.clone();
        let effective = lead.harness;
        let session_harness = self
            .lead_model(cx)
            .and_then(|m| m.read(cx).entry().and_then(|e| e.harness))
            .or(lead.session_harness);
        let pending_switch = session_harness.filter(|h| *h != effective).map(|_| {
            tracked(
                "lead-dock-harness-pending",
                div()
                    .relative()
                    .border_b_1()
                    .border_color(t.edge_2)
                    .px(zpx(14.0))
                    .py(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(format!(
                        "Next message starts a fresh {} Lead with context carried over.",
                        effective.display_name()
                    )),
            )
        });
        let dock_height = self.dock.dock_height.clone();
        Some(
            tracked(
                "lead-dock",
                anchor(
                    "lead-dock",
                    div()
                        .relative()
                        .flex_none()
                        .border_t_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    let visible = bounds.intersect(&window.content_mask().bounds);
                                    dock_height.set(if visible.is_empty() {
                                        0.0
                                    } else {
                                        f32::from(visible.size.height)
                                    });
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(header)
                        .child(
                            div()
                                .px(zpx(24.0))
                                .pt(zpx(4.0))
                                .pb(zpx(14.0))
                                .flex()
                                .flex_col()
                                .gap(zpx(10.0))
                                .children(question)
                                .child(tracked(
                                    "lead-dock-input",
                                    anchor(
                                        "lead-dock-input",
                                        div()
                                            .relative()
                                            .rounded(zpx(5.0))
                                            .border_1()
                                            .border_color(if focused {
                                                t.ink_dim.opacity(0.7)
                                            } else {
                                                t.edge
                                            })
                                            .bg(t.surface)
                                            .children(note)
                                            .children(pending_switch)
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .pl(zpx(8.0))
                                                    .child(div().flex_1().min_w_0().child(ask)),
                                            ),
                                        cx,
                                    ),
                                )),
                        ),
                    cx,
                ),
            )
            .into_any_element(),
        )
    }

    /// The expanded dock: the panel slides up over the board, then shows the chat and the Lead panel.
    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let project = self.props.project.as_deref()?;
        let lead = self.lead_for(project, cx)?;
        let phase = self.dock.phase;
        if phase == DockPhase::Closed {
            return None;
        }
        let t = tokens(cx);
        let header = self.header(&lead, true, cx);
        let content = self.dock.mounted().then(|| {
            let note = self.note_strip(lead.workstream_id.as_deref(), Ground::Panel, cx);
            let split = self.render_split(project, &lead, cx);
            let body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .children(note)
                .child(split);
            let id = ("lead-dock-fade", self.dock.motion as usize);
            match phase {
                DockPhase::Fading => body
                    .with_animation(id, Animation::new(QUICK).with_easing(ease_in), |el, d| {
                        el.opacity(1.0 - d)
                    })
                    .into_any_element(),
                _ if !self.dock.fades_in => body.into_any_element(),
                _ => body
                    .with_animation(id, Animation::new(QUICK).with_easing(ease_std), |el, d| {
                        el.opacity(d)
                    })
                    .into_any_element(),
            }
        });
        // `down` runs from 0, open, to 1, where the docked dock's top edge is.
        let rise = self.dock.rise;
        let top = move |down: f32| gpui::px(REST_TOP + (rise - REST_TOP) * down);
        let panel = tracked(
            "lead-dock-panel",
            div()
                .id("lead-dock-panel")
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .top(top(0.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_t_1()
                .border_color(t.edge)
                .bg(t.panel)
                .occlude()
                .child(header)
                .children(content),
        );
        let id = ("lead-dock-slide", self.dock.motion as usize);
        let gentle = phase.motion().unwrap_or_default();
        Some(match phase {
            DockPhase::Growing => panel
                .with_animation(
                    id,
                    Animation::new(gentle).with_easing(ease_std),
                    move |el, d| el.top(top(1.0 - d)),
                )
                .into_any_element(),
            DockPhase::Shrinking => panel
                .with_animation(
                    id,
                    Animation::new(gentle).with_easing(ease_in),
                    move |el, d| el.top(top(d)),
                )
                .into_any_element(),
            _ => panel.into_any_element(),
        })
    }

    /// One css px in window px at the current zoom.
    pub(super) fn css_px(window: &Window) -> f32 {
        f32::from(zpx(1.0).to_pixels(window.rem_size()))
    }

    fn resize_lead(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((width, from)) = self.dock.resize_from else {
            return;
        };
        let max = max_beside(self.dock.split.get());
        // The panel sits right of the edge, so dragging left widens it.
        let next = (width - (x - from) / Self::css_px(window)).clamp(WIDTH_MIN, max);
        if self.dock.dragging != Some(next) {
            self.dock.dragging = Some(next);
            cx.notify();
        }
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        self.dock.resize_from = None;
        if let Some(width) = self.dock.dragging.take() {
            self.props.lead_state.width = width;
            let _ = self.nav.update(cx, |n, _| {
                n.state.lead.width = width;
                n.save();
            });
            cx.notify();
        }
    }

    /// `LeadDockSplit`: the chat, and right of it behind a splitter, the Lead panel.
    fn render_split(&self, project: &str, lead: &LeadView, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let row = self.dock.split.get();
        let width = self
            .dock
            .dragging
            .unwrap_or_else(|| self.props.lead_state.width_in(row));
        // Read in render, the tracker is empty; the row's width comes from the last prepaint.
        let measure = {
            let (split, view) = (self.dock.split.clone(), cx.entity_id());
            canvas(
                move |bounds, window, cx| {
                    let row = f32::from(bounds.size.width) / Self::css_px(window);
                    if (split.get() - row).abs() > 0.5 {
                        split.set(row);
                        cx.defer(move |cx| cx.notify(view));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let opened = (self.shown_chat().and_then(|c| SessionTab::of(&c.view)))
            .is_some_and(|tab| tab.read(cx).composer(cx).is_some());
        let reading = self.reading(project, cx).is_some();
        let chat = match self.shown_chat().filter(|_| opened) {
            _ if reading => self.threads.clone().into_any_element(),
            Some(chat) => chat.view.clone().into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child(spinner(t))
                .into_any_element(),
        };
        let scripts = lead
            .workstream_id
            .as_deref()
            .and_then(|ws| self.scripts.read(cx).mounted_right(ws));
        let panel = (!self.props.lead_panel_hidden).then(|| {
            let extent = Extent {
                size: width,
                min: WIDTH_MIN,
                max: max_beside(self.dock.split.get()),
                grows: -1.0,
            };
            let this = cx.weak_entity();
            let resize = move |next, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.props.lead_state.width = next;
                    let _ = this.nav.update(cx, |n, _| {
                        n.state.lead.width = next;
                        n.save();
                    });
                    cx.notify();
                });
            };
            let edge = tracked(
                "lead-panel-edge",
                anchor(
                    "lead-panel-edge",
                    splitter::keyed("lead-panel-edge", Axis::X, extent, resize, cx)
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(zpx(-5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, _| {
                                this.dock.resize_from = Some((width, f32::from(e.position.x)));
                            }),
                        )
                        .on_drag(ResizeLead, |_, _, _, cx| cx.new(|_| EmptyView)),
                    cx,
                ),
            );
            tracked(
                "lead-panel",
                anchor(
                    "lead-panel",
                    div()
                        .relative()
                        .w(zpx(width))
                        .flex_none()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .border_l_1()
                        .border_color(t.edge)
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .child(self.render_lead_panel(project, lead, cx)),
                        )
                        .children(scripts.map(|dock| {
                            tracked(
                                "lead-panel-scripts",
                                div().flex_none().bg(t.panel).child(dock),
                            )
                        }))
                        .child(edge),
                    cx,
                ),
            )
        });
        tracked(
            "lead-dock-split",
            div()
                .id("lead-dock-split")
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .on_drag_move::<ResizeLead>(cx.listener(
                    |this, e: &DragMoveEvent<ResizeLead>, window, cx| {
                        this.resize_lead(f32::from(e.event.position.x), window, cx)
                    },
                ))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.end_resize(cx)),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.end_resize(cx)),
                )
                .child(measure)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(chat),
                )
                .children(panel),
        )
        .into_any_element()
    }

    fn ensure_host_poll(&mut self, cx: &mut Context<Self>) {
        self.services
            .host_stats
            .update(cx, |h, cx| h.set_lead_panel(true, cx));
        if self.dock.host_observe.is_none() {
            let feed = self.services.host_stats.clone();
            self.dock.host_observe = Some(cx.observe(&feed, |_, _, cx| cx.notify()));
        }
    }

    fn stop_host_poll(&mut self, cx: &mut Context<Self>) {
        self.dock.host_observe = None;
        self.services
            .host_stats
            .update(cx, |h, cx| h.set_lead_panel(false, cx));
    }

    pub(super) fn host_stats(&self, cx: &App) -> Option<HostStats> {
        self.dock
            .host_observe
            .as_ref()
            .and_then(|_| self.services.host_stats.read(cx).current(cx))
    }

    pub(super) fn host_dump(&self, cx: &App) -> serde_json::Value {
        let stats = self.host_stats(cx);
        serde_json::json!(stats.map(|s| serde_json::json!({
            "cores": s.cpus,
            "meters": s.cpu_percent.is_some(),
        })))
    }

    pub(super) fn panel_dump(&self, cx: &App) -> Option<serde_json::Value> {
        let chat = self.shown_chat().filter(|_| self.dock.mounted())?;
        let mut dump = kinds::get(SESSION, cx)?.dump(&chat.view, cx);
        let fields = dump.as_object_mut()?;
        let shown = SessionTab::of(&chat.view)?;
        fields.insert("session".into(), shown.read(cx).session_id().into());
        fields.insert("past".into(), self.dock.past.is_some().into());
        Some(dump)
    }

    pub(super) fn question_dump(&self, cx: &App) -> Option<String> {
        self.dock
            .question
            .as_ref()
            .map(|q| q.read(cx).request_id().to_string())
    }
}

impl Render for LeadDockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        match self.render_dock(window, cx) {
            Some(el) => el,
            None => div().into_any_element(),
        }
    }
}

impl Navigation {
    /// The tour's `setLeadDockExpanded` on the project's board; syncs the dock outside render.
    pub(crate) fn reveal_lead(&mut self, project: &str, expanded: bool, cx: &mut Context<Self>) {
        self.go(Route::project(project), cx);
        self.set_lead_expanded(project, expanded, cx);
    }

    pub(crate) fn set_lead_expanded(
        &mut self,
        project: &str,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        match expanded {
            true => self.state.lead.set_expanded(project, true),
            false => self.fold_lead(project, cx),
        }
        self.save();
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| d.sync(props, cx));
        cx.notify();
    }

    pub(crate) fn lead_expanded(&self, project: &str, lead: &LeadView, cx: &App) -> bool {
        self.state.lead.expanded.contains(project)
            && (self
                .lead_past
                .as_ref()
                .is_some_and(|p| p.project == project)
                || lead.session_id.is_some()
                || self.lead_dock.read(cx).shows_emptied(lead, cx))
    }

    /// `leadMainId`: the expanded Lead's workstream, while the board shows no item.
    pub(crate) fn lead_main_workstream(&self, cx: &App) -> Option<String> {
        let project = self
            .route
            .project_path()
            .filter(|_| self.route.item().is_none())?;
        let lead = self.lead_for(project, cx)?;
        self.lead_expanded(project, &lead, cx)
            .then_some(lead.workstream_id)
            .flatten()
    }

    /// `leadMainId`'s view: the expanded Lead's chat.
    pub(crate) fn lead_main_view(&self, cx: &App) -> Option<AnyView> {
        let ws = self.lead_main_workstream(cx)?;
        self.lead_dock.read(cx).lead_main_view(&ws)
    }

    /// The Lead's open question, docked or in its chat.
    pub(crate) fn lead_asking(&self, cx: &App) -> bool {
        self.lead_dock.read(cx).lead_asking(cx)
    }

    /// The Lead's live session model, when its chat view is built.
    pub(crate) fn lead_model(&self, cx: &App) -> Option<Entity<SessionModel>> {
        self.lead_dock.read(cx).lead_model(cx)
    }

    /// The docked Lead ask field, when the dock renders one.
    pub fn lead_ask(&self, cx: &App) -> Option<Entity<super::LeadAsk>> {
        let project = self.route.project_path()?;
        self.lead_dock.read(cx).ask_for(project, cx)
    }

    pub fn lead_go(&mut self, event: DockEvent, window: &mut Window, cx: &mut Context<Self>) {
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| {
            d.sync(props, cx);
            d.lead_go(event, window, cx);
        });
    }

    pub fn follow_lead_note(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        self.lead_dock
            .update(cx, |d, cx| d.follow_lead_note(event, cx));
    }
}
