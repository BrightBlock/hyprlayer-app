//! `LeadDock.tsx` and `LeadSplit.tsx`: the board's Lead dock, its header and Remote Control, and
//! the expanded panel that slides over the board with the Lead's chat beside the Lead panel.

use std::cell::Cell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, radians, svg, Anchor, Animation, AnimationExt as _, AnyElement, AnyView, App,
    AppContext as _, Context, DragMoveEvent, EmptyView, Entity, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Task,
    TimedTransformation, Transformation, Window,
};
use gpui_component::{IconName, IconNamed as _};
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_core::models::{RuntimeEvent, UiRequest};
use hyprlayer_models::{Harness, HostStats, LeadView};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tip, tracked, Tracker};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::harness;
use super::phase::{DockEvent, DockPhase, QUICK};
use super::state::{max_beside, WIDTH_MIN};
use crate::error::UiError;
use crate::features::session::model::SessionModel;
use crate::features::session::question::Question;
use crate::features::session::store;
use crate::features::session::tab::SessionTab;
use crate::features::settings::ui as settings_ui;
use crate::navigation::Navigation;
use crate::query::{fetch, Query};
use crate::tabs::kinds;
use crate::tabs::tree::{Tab, TabSpec, SESSION};

/// `useHostStats`'s refetch interval.
const HOST_POLL: Duration = Duration::from_secs(3);
const HEADER_H: f32 = 34.0;
const RELIST_EVERY: Duration = Duration::from_secs(1);
const RELISTS: usize = 10;

/// A note the Lead raised with `notify_user`, shown on the dock until dismissed or answered.
#[derive(Clone, Debug)]
pub struct Note {
    pub title: String,
    pub body: String,
}

struct HostPoll {
    query: Entity<Query<(), HostStats>>,
    _observe: Subscription,
    _poll: Task<()>,
}

/// The Lead's tab view the dock shows, and the watch that re-renders the header as it changes.
struct Chat {
    workstream: String,
    tab: u32,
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
    /// How far the panel's top slides, in window px: the board's height less the docked dock's.
    rise: f32,
    settle: Option<Task<()>>,
    /// The panel's width and the pointer's x when an edge drag started.
    resize_from: Option<(f32, f32)>,
    /// The width an edge drag holds until release, which saves it (`useDraggedSize`).
    dragging: Option<f32>,
    /// The split row's width in css px, measured each prepaint; 0 until it lays out.
    split: Rc<Cell<f32>>,
    host: Option<HostPoll>,
    chat: Option<Chat>,
    question: Option<Entity<Question>>,
    notes: HashMap<String, Note>,
    remote_pending: bool,
    pub(crate) harness_pending: bool,
    pub(crate) harness_open: bool,
    pub(crate) harness_error: Option<UiError>,
    focus_chat: bool,
    /// The project a send from the dock landed for; it expands once the Lead has a session.
    pub expand_on_send: Option<String>,
    /// The Lead session the live list missed, and the re-reads chasing it.
    relist: Option<(String, Option<Task<()>>)>,
}

struct ResizeLead;

impl LeadDock {
    pub fn stop_host(&mut self) {
        self.host = None;
    }

    pub fn note(&self, workstream: Option<&str>) -> Option<&Note> {
        self.notes.get(workstream?)
    }

    pub fn clear_note(&mut self, workstream: Option<&str>) {
        if let Some(ws) = workstream {
            self.notes.remove(ws);
        }
    }

    fn mounted(&self) -> bool {
        matches!(self.phase, DockPhase::Open | DockPhase::Fading)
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
fn compact_age(epoch_ms: f64) -> String {
    let minutes = ((crate::format::now_ms() - epoch_ms) / 60_000.0)
        .max(0.0)
        .floor() as u64;
    let (hours, days) = (minutes / 60, minutes / 1440);
    match () {
        _ if minutes < 60 => format!("{minutes}m"),
        _ if hours < 24 => format!("{hours}h"),
        _ if days < 7 => format!("{days}d"),
        _ if days / 7 < 5 => format!("{}w", days / 7),
        _ if days < 365 => format!("{}mo", days / 30),
        _ => format!("{}y", days / 365),
    }
}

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
    svg()
        .path(IconName::LoaderCircle.path())
        .size(Size::Xs.px())
        .flex_none()
        .text_color(t.ink_dim)
        .with_timed_transformation(TimedTransformation::rotation(
            Duration::from_secs(1),
            Transformation::rotate(radians(0.0)),
        ))
}

/// "Lead: <reply> · 3m", the summary in its place once the server has one.
fn header_line(summary: Option<&str>, reply: Option<&str>, age: &str, t: Tokens) -> StyledText {
    let Some(reply) = reply else {
        return StyledText::new("No replies yet");
    };
    let dim = HighlightStyle {
        color: Some(t.ink_4),
        ..Default::default()
    };
    let mut text = String::new();
    let mut marks = Vec::new();
    match summary {
        Some(summary) => text.push_str(summary),
        None => {
            text.push_str("Lead:");
            marks.push((0..text.len(), dim));
            text.push(' ');
            text.push_str(reply);
        }
    }
    if !age.is_empty() {
        let from = text.len();
        text.push_str(&format!(" · {age}"));
        marks.push((from..text.len(), dim));
    }
    StyledText::new(text).with_highlights(marks)
}

fn icon_button(id: impl Into<SharedString>, active: bool, t: Tokens) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .id(id)
        .relative()
        .size(zpx(24.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0))
        .cursor_pointer()
        .map(|el| {
            if active {
                el.bg(t.panel_2).text_color(t.ink)
            } else {
                el.text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
            }
        })
}

impl Navigation {
    /// The tour's `setLeadDockExpanded` on the project's board; the dock jumps there next render.
    pub(crate) fn reveal_lead(&mut self, project: &str, expanded: bool, cx: &mut Context<Self>) {
        if self.route.project_path() != Some(project) || self.route.item().is_some() {
            self.go(crate::navigation::Route::project(project), cx);
        }
        self.state.lead.set_expanded(project, expanded);
        self.save();
        cx.notify();
    }

    /// `useLeadDockExpanded`, for a Lead with a session.
    pub(crate) fn lead_expanded(&self, project: &str, lead: &LeadView) -> bool {
        self.state.lead.expanded.contains(project) && lead.session_id.is_some()
    }

    /// `leadMainId`: the expanded Lead's workstream, while the board shows no item.
    pub(crate) fn lead_main_workstream(&self, cx: &App) -> Option<String> {
        let project = self
            .route
            .project_path()
            .filter(|_| self.route.item().is_none())?;
        let lead = self.lead_for(project, cx)?;
        self.lead_expanded(project, &lead)
            .then_some(lead.workstream_id)
            .flatten()
    }

    /// `leadMainId`'s view: the expanded Lead's chat.
    pub(crate) fn lead_main_view(&self, cx: &App) -> Option<AnyView> {
        let ws = self.lead_main_workstream(cx)?;
        let chat = self.lead.chat.as_ref()?;
        (chat.workstream == ws).then(|| chat.view.clone())
    }

    /// The dock is up over the board, so its header and Remote Control are the panel's.
    pub(crate) fn lead_dock_open(&self) -> bool {
        self.lead.phase != DockPhase::Closed
    }

    /// The Lead's open question, docked or in its chat.
    pub(crate) fn lead_asking(&self, cx: &App) -> bool {
        self.lead.question.is_some()
            || self.lead_model(cx).is_some_and(|m| {
                m.read(cx)
                    .entry()
                    .is_some_and(|e| e.view.pending_question.is_some())
            })
    }

    /// The saved state rules a project shown afresh; a change from elsewhere jumps without motion.
    fn sync_lead_phase(&mut self, project: &str, lead: &LeadView) {
        let saved = self.state.lead.expanded.contains(project) && lead.session_id.is_some();
        if self.lead.project.as_deref() != Some(project) {
            self.lead.project = Some(project.to_string());
            self.lead.phase = if saved {
                DockPhase::Open
            } else {
                DockPhase::Closed
            };
            self.lead.settle = None;
            return;
        }
        let event = if saved {
            DockEvent::Restored
        } else {
            DockEvent::Dropped
        };
        self.lead.phase = self.lead.phase.next(event);
    }

    /// A send for another project is dropped; one whose Lead has no session yet waits for it.
    fn expand_after_send(
        &mut self,
        project: &str,
        lead: &LeadView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = self.lead.expand_on_send.take().filter(|p| p == project);
        match (pending, &lead.session_id) {
            (Some(_), Some(_)) => cx.defer_in(window, |this, window, cx| {
                this.lead_go(DockEvent::Expand, window, cx)
            }),
            (pending, _) => self.lead.expand_on_send = pending,
        }
    }

    /// Board height less the docked dock's: where the sliding panel's top starts or ends.
    fn measure_rise(&self, cx: &App) -> f32 {
        let height = |id: &str| Tracker::find(cx, id).map_or(0.0, |b| f32::from(b.size.height));
        (height("board-page") - height("lead-dock")).max(0.0)
    }

    pub fn lead_go(&mut self, event: DockEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.route.project_path().map(str::to_string) else {
            return;
        };
        let Some(lead) = self.lead_for(&project, cx) else {
            return;
        };
        let (from, next) = (self.lead.phase, self.lead.phase.next(event));
        if next == from {
            return;
        }
        if matches!(next, DockPhase::Growing | DockPhase::Shrinking) {
            self.lead.rise = self.measure_rise(cx);
        }
        if next == DockPhase::Growing {
            if let (Some(ws), Some(session)) = (&lead.workstream_id, &lead.session_id) {
                self.select_agent_tab(ws, session, "Lead Engineer", cx);
            }
            self.state.lead.set_expanded(&project, true);
            self.save();
            self.lead.focus_chat = true;
        }
        if from == DockPhase::Shrinking && next == DockPhase::Closed {
            self.state.lead.set_expanded(&project, false);
            self.save();
            let focus = gpui::Focusable::focus_handle(self, cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        self.lead.phase = next;
        self.lead.motion += 1;
        self.lead.settle = next.motion().map(|wait| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.lead_go(DockEvent::Settled, window, cx)
                });
            })
        });
        cx.notify();
    }

    /// The Lead's tab in its workstream, added in the background on first sight; one the user
    /// archived stays archived until the dock expands.
    fn lead_tab(&mut self, workstream: &str, session: &str) -> Option<Tab> {
        let same = |spec: &TabSpec| spec.kind == SESSION && spec.key.as_deref() == Some(session);
        let tabs = self.tabs(workstream);
        if let Some(tab) = tabs.tabs.iter().find(|t| same(&t.spec)) {
            return Some(tab.clone());
        }
        if tabs.archived.iter().any(|a| same(&a.spec)) {
            return None;
        }
        let id = tabs.append_background(TabSpec {
            kind: SESSION.into(),
            key: Some(session.to_string()),
            title: "Lead Engineer".into(),
            adopted: true,
            origin: None,
            ..Default::default()
        });
        let tab = tabs.tabs.iter().find(|t| t.id == id).cloned();
        self.save();
        tab
    }

    /// `useFollowLead`: the Lead's chat is its tab's view, built once the session is listed so its
    /// model opens at once; that build focuses its composer, which the dock gives back.
    fn follow_lead(&mut self, lead: &LeadView, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(ws), Some(session)) = (lead.workstream_id.clone(), lead.session_id.clone())
        else {
            self.lead.chat = None;
            return;
        };
        let Some(tab) = self.lead_tab(&ws, &session) else {
            self.lead.chat = None;
            return;
        };
        if self
            .lead
            .chat
            .as_ref()
            .is_some_and(|c| c.workstream == ws && c.tab == tab.id)
        {
            return;
        }
        let listed = (self.sessions.read(cx).current(cx))
            .is_some_and(|rows| rows.iter().any(|a| a.session.id == session));
        self.relist(&session, listed, cx);
        let view = match self.built_view(&ws, tab.id) {
            Some(view) => view,
            None => {
                // An unlisted Lead's tab reads its log once the list is in, if it has ended.
                if !listed && self.sessions.read(cx).current(cx).is_none() {
                    return;
                }
                let focused = window.focused(cx);
                let view = self.tab_view(&ws, &tab, window, cx);
                let shell = gpui::Focusable::focus_handle(self, cx);
                window.defer(cx, move |window, cx| {
                    focused.unwrap_or(shell).focus(window, cx)
                });
                view
            }
        };
        let Some(entity) = SessionTab::of(&view) else {
            return;
        };
        let observe = cx.observe(&entity, |_, _, cx| cx.notify());
        self.lead.chat = Some(Chat {
            workstream: ws,
            tab: tab.id,
            view,
            _observe: observe,
        });
    }

    /// The live list missed a running Lead in 2 of 9 E2E runs, likely a read landing before its
    /// registration with no later event to re-read it, so a missed session is re-read for a while.
    fn relist(&mut self, session: &str, listed: bool, cx: &mut Context<Self>) {
        match &mut self.lead.relist {
            Some((id, task)) if id == session => {
                if listed {
                    *task = None;
                }
            }
            _ if listed => {}
            _ => {
                let sessions = self.sessions.downgrade();
                let task = cx.spawn(async move |_, cx| {
                    for _ in 0..RELISTS {
                        cx.background_executor().timer(RELIST_EVERY).await;
                        if sessions.update(cx, |q, cx| q.invalidate(cx)).is_err() {
                            return;
                        }
                    }
                });
                self.lead.relist = Some((session.to_string(), Some(task)));
            }
        }
    }

    pub(crate) fn lead_model(&self, cx: &App) -> Option<Entity<SessionModel>> {
        let chat = self.lead.chat.as_ref()?;
        SessionTab::of(&chat.view)?.read(cx).model().cloned()
    }

    pub fn lead_reply(&self, cx: &App) -> Option<String> {
        latest_reply(self.lead_model(cx)?.read(cx))
    }

    /// `isWorking` from the open model, else the listed row's flag.
    fn lead_working(&self, lead: &LeadView, cx: &App) -> bool {
        let row = || {
            let session = lead.session_id.as_deref()?;
            let rows = self.sessions.read(cx).current(cx)?;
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
        let rows = self.sessions.read(cx).current(cx)?;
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
                    .lead
                    .question
                    .as_ref()
                    .map(|q| q.read(cx).request_id().to_string())
                    != Some(p.request_id.clone()) =>
            {
                self.lead.question = Some(cx.new(|_| Question::new(model, p)));
            }
            (None, _) => self.lead.question = None,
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
            self.lead.notes.insert(workstream_id.clone(), note);
            cx.notify();
        }
    }

    fn header(&mut self, lead: &LeadView, expanded: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let started = lead.session_id.is_some();
        let event = if expanded {
            DockEvent::Minimize
        } else {
            DockEvent::Expand
        };
        let reply = self.lead_reply(cx);
        let working = self.lead_working(lead, cx);
        let age = match (&reply, working) {
            (Some(_), false) => self.lead_last_active(lead, cx).map(compact_age),
            _ => None,
        }
        .unwrap_or_default();
        let line = header_line(lead.summary.as_deref(), reply.as_deref(), &age, t);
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
            .when(started, |el| {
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
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(line),
            )
            .children(working.then(|| spinner(t)));
        let turned = !expanded || self.lead.phase == DockPhase::Shrinking;
        let chevron = started.then(|| {
            let id = if expanded {
                "lead-dock-minimize"
            } else {
                "lead-dock-expand"
            };
            tracked(
                id,
                div()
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
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.lead_go(event, window, cx)),
                    )
                    .child(icon(Key::ChevronDown, Size::Xs).rotate(radians(if turned {
                        PI
                    } else {
                        0.0
                    }))),
            )
        });
        let row = div()
            .relative()
            .h(zpx(HEADER_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pr(zpx(6.0))
            .pl(zpx(24.0))
            .child(title)
            .child(self.remote_control(lead, prefix, cx))
            .children(chevron);
        tracked(format!("{prefix}-header"), row).into_any_element()
    }

    /// `RemoteControl`: Open in Claude and Copy link while a link exists, then the toggle.
    fn remote_control(&self, lead: &LeadView, prefix: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let on = lead.remote_control;
        let link = lead.remote_control_url.clone().filter(|_| on);
        let link_shown = link.is_some();
        let pending = self.lead.remote_pending;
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
                        .on_click(move |_, _, cx| crate::effects::open_link(open_url.clone(), cx))
                        .child("Open in Claude"),
                )
                .into_any_element(),
                tracked(
                    copy_id.clone(),
                    icon_button(copy_id, false, t)
                        .tooltip(tip("Copy link"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_remote_link(copy_url.clone(), cx)
                        }))
                        .child(icon(Key::Copy, Size::Xs)),
                )
                .into_any_element(),
            ]
        });
        let toggle_id = format!("{prefix}-remote");
        let title = match (on, link_shown) {
            (false, _) => "Turn on Remote Control to reach this Lead from the Claude app",
            (true, true) => "Remote Control is on. Click to turn it off.",
            (true, false) => "Remote Control is on. The Claude app link appears when the Lead is running. Click to turn it off.",
        };
        let toggle = tracked(
            toggle_id.clone(),
            icon_button(toggle_id, on, t)
                .tooltip(tip(title))
                .when(pending, |el| {
                    el.opacity(0.5).cursor_default().child(spinner(t))
                })
                .when(!pending, |el| {
                    let glyph = if on { Key::LeadRemote } else { Key::LeadLocal };
                    el.on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_remote_control(!on, window, cx)
                    }))
                    .child(icon(glyph, Size::Xs))
                }),
        );
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .children(actions.into_iter().flatten())
            .child(toggle)
            .into_any_element()
    }

    pub fn toggle_remote_control(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.route.project_path().map(str::to_string) else {
            return;
        };
        self.lead.remote_pending = true;
        cx.notify();
        self.rpc(
            move |c| async move { c.set_lead_remote_control(project, enabled).await },
            move |this, result, _, cx| {
                this.lead.remote_pending = false;
                this.leads.update(cx, |q, cx| q.invalidate(cx));
                if let Err(e) = result {
                    let verb = if enabled { "on" } else { "off" };
                    this.fail(
                        &crate::error::UiError {
                            message: format!("Couldn't turn Remote Control {verb}: {}", e.message),
                            ..e
                        },
                        cx,
                    );
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub fn copy_remote_link(&mut self, url: String, cx: &mut Context<Self>) {
        match crate::effects::try_run(crate::effects::Effect::Copy { text: url }, cx) {
            Ok(()) => self.note("Remote Control link copied", cx),
            Err(e) => log::warn!("{e}"),
        }
    }

    /// Project-scoped engine switch (`set_lead_harness(project_path, harness) -> LeadView`).
    pub fn switch_lead_harness(
        &mut self,
        project: String,
        harness: Harness,
        from_bar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lead.harness_open = false;
        self.lead.harness_error = None;
        let unsupported = self
            .connection
            .read(cx)
            .client()
            .is_some_and(|c| !c.server_features().lead_harness);
        if unsupported {
            self.lead.harness_error = Some(UiError::from(
                hyprlayer_client::error::AppError::server_unavailable_with(
                    "This Hyprlayer server can't change the Lead's engine.",
                    "Update it from the Hyprlayer server panel.",
                ),
            ));
            if from_bar {
                self.controls.open_lead_harness();
            }
            cx.notify();
            return;
        }
        self.lead.harness_pending = true;
        cx.notify();
        self.rpc(
            move |c| async move {
                // server-compat: gated on lead_harness
                c.set_lead_harness(project, harness).await
            },
            move |this, result, _, cx| {
                this.lead.harness_pending = false;
                this.leads.update(cx, |q, cx| q.invalidate(cx));
                match result {
                    Ok(_) => {
                        if from_bar {
                            this.controls.close();
                        }
                    }
                    Err(e) => {
                        this.lead.harness_error = Some(e);
                        if from_bar {
                            this.controls.open_lead_harness();
                        }
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn lead_dock_harness(&self, lead: &LeadView, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let current = lead.harness;
        let pending = self.lead.harness_pending;
        let label = harness::short_label(current);
        let tooltip = format!("Lead engine: {label}. {}", harness::SWITCH_NOTE);
        let trigger = tracked(
            "lead-dock-harness",
            div()
                .id("lead-dock-harness")
                .relative()
                .h(zpx(28.0))
                .px(zpx(8.0))
                .flex_none()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .typed(Type::Ui)
                .text_color(t.ink_2)
                .when(!pending, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                })
                .when(pending, |el| el.opacity(0.5).cursor_default())
                .when(!self.lead.harness_open, |el| el.tooltip(tip(tooltip)))
                .children(harness::trigger_content(current, pending, cx)),
        );
        if pending {
            return trigger.into_any_element();
        }
        let nav_toggle = cx.weak_entity();
        let nav_pick = cx.weak_entity();
        let project = lead.project_path.clone();
        popover("lead-dock-harness:popover")
            .anchor(Anchor::BottomLeft)
            .appearance(false)
            .open(self.lead.harness_open)
            .on_open_change(move |open, _, cx| {
                let _ = nav_toggle.update(cx, |this, cx| {
                    this.lead.harness_open = *open;
                    cx.notify();
                });
            })
            .trigger(popover::trigger(trigger))
            .content(move |_, _, cx| {
                let (nav, project) = (nav_pick.clone(), project.clone());
                harness::render_menu(
                    "lead-dock-harness",
                    current,
                    None,
                    move |picked, window, cx| {
                        let _ = nav.update(cx, |this, cx| {
                            if picked == current {
                                this.lead.harness_open = false;
                                cx.notify();
                            } else {
                                this.switch_lead_harness(
                                    project.clone(),
                                    picked,
                                    false,
                                    window,
                                    cx,
                                );
                            }
                        });
                    },
                    cx,
                )
            })
            .into_any_element()
    }

    fn note_strip(&self, workstream: Option<&str>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = self.lead.note(workstream)?.clone();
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
                        icon_button("lead-note-dismiss", false, t)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.lead.clear_note(ws.as_deref());
                                cx.notify();
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ),
            )
            .into_any_element(),
        )
    }

    /// The docked dock: its header, the Lead's question, and the ask bar.
    pub fn render_lead_dock(
        &mut self,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lead = self.lead_for(project, cx)?;
        self.sync_lead_phase(project, &lead);
        self.expand_after_send(project, &lead, window, cx);
        self.follow_lead(&lead, window, cx);
        self.follow_lead_question(cx);
        let t = tokens(cx);
        if self.lead_ask.as_ref().is_none_or(|(p, _)| p != project) {
            let (nav, path) = (cx.entity().downgrade(), project.to_string());
            let ask = cx.new(|cx| super::LeadAsk::new(nav, path.clone(), window, cx));
            self.lead_ask = Some((path, ask));
        }
        let ask = self.lead_ask.as_ref().map(|(_, a)| a.clone())?;
        let focused =
            gpui::Focusable::focus_handle(ask.read(cx).input.read(cx), cx).is_focused(window);
        let header = self.header(&lead, false, cx);
        let note = self.note_strip(lead.workstream_id.as_deref(), cx);
        let question = self.lead.question.clone();
        let effective = lead.harness;
        let session_harness = self
            .lead_model(cx)
            .and_then(|m| m.read(cx).entry().and_then(|e| e.harness));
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
                        harness::short_label(effective)
                    )),
            )
        });
        let harness_switch = self.lead_dock_harness(&lead, cx);
        let nav_clear = cx.weak_entity();
        let harness_error = self.lead.harness_error.as_ref().map(|err| {
            let nav = nav_clear.clone();
            settings_ui::error_note(
                "lead-dock-harness:error",
                err,
                Some(settings_ui::click(move |_, cx| {
                    let _ = nav.update(cx, |this, cx| {
                        this.lead.harness_error = None;
                        cx.notify();
                    });
                })),
                cx,
            )
        });
        Some(
            tracked(
                "lead-dock",
                div()
                    .relative()
                    .flex_none()
                    .border_t_1()
                    .border_color(t.edge)
                    .bg(t.panel)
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
                                            .child(harness_switch)
                                            .child(div().flex_1().min_w_0().child(ask)),
                                    ),
                            ))
                            .children(harness_error),
                    ),
            )
            .into_any_element(),
        )
    }

    /// The expanded dock: the panel slides up over the board, then shows the chat and the Lead panel.
    pub fn render_lead_overlay(
        &mut self,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lead = self.lead_for(project, cx)?;
        let phase = self.lead.phase;
        if phase == DockPhase::Closed {
            self.lead.stop_host();
            return None;
        }
        let t = tokens(cx);
        let header = self.header(&lead, true, cx);
        let content = self.lead.mounted().then(|| {
            let note = self.note_strip(lead.workstream_id.as_deref(), cx);
            let split = self.render_split(project, &lead, cx);
            let body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .children(note)
                .child(split);
            let id = ("lead-dock-fade", self.lead.motion as usize);
            match phase {
                DockPhase::Fading => body
                    .with_animation(id, Animation::new(QUICK).with_easing(ease_in), |el, d| {
                        el.opacity(1.0 - d)
                    })
                    .into_any_element(),
                _ => body
                    .with_animation(id, Animation::new(QUICK).with_easing(ease_std), |el, d| {
                        el.opacity(d)
                    })
                    .into_any_element(),
            }
        });
        if !self.lead.mounted() {
            self.lead.stop_host();
        }
        if self.lead.focus_chat && phase == DockPhase::Open {
            if let Some(chat) = self.lead.chat.as_ref().map(|c| c.view.clone()) {
                self.lead.focus_chat = false;
                if let Some(kind) = kinds::get(SESSION, cx) {
                    kind.focus(&chat, window, cx);
                }
            }
        }
        let panel = tracked(
            "lead-dock-panel",
            div()
                .id("lead-dock-panel")
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .top_0()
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
        let (rise, id) = (
            self.lead.rise,
            ("lead-dock-slide", self.lead.motion as usize),
        );
        let gentle = phase.motion().unwrap_or_default();
        Some(match phase {
            DockPhase::Growing => panel
                .with_animation(
                    id,
                    Animation::new(gentle).with_easing(ease_std),
                    move |el, d| el.top(gpui::px(rise * (1.0 - d))),
                )
                .into_any_element(),
            DockPhase::Shrinking => panel
                .with_animation(
                    id,
                    Animation::new(gentle).with_easing(ease_in),
                    move |el, d| el.top(gpui::px(rise * d)),
                )
                .into_any_element(),
            _ => panel.into_any_element(),
        })
    }

    /// One css px in window px at the current zoom.
    fn css_px(window: &Window) -> f32 {
        f32::from(zpx(1.0).to_pixels(window.rem_size()))
    }

    fn resize_lead(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((width, from)) = self.lead.resize_from else {
            return;
        };
        let max = max_beside(self.lead.split.get());
        // The panel sits right of the edge, so dragging left widens it.
        let next = (width - (x - from) / Self::css_px(window)).clamp(WIDTH_MIN, max);
        if self.lead.dragging != Some(next) {
            self.lead.dragging = Some(next);
            cx.notify();
        }
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        self.lead.resize_from = None;
        if let Some(width) = self.lead.dragging.take() {
            self.state.lead.width = width;
            self.save();
            cx.notify();
        }
    }

    /// `LeadDockSplit`: the chat, and right of it behind a splitter, the Lead panel.
    fn render_split(
        &mut self,
        project: &str,
        lead: &LeadView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let row = self.lead.split.get();
        let width = self
            .lead
            .dragging
            .unwrap_or_else(|| self.state.lead.width_in(row));
        // Read in render, the tracker is empty; the row's width comes from the last prepaint.
        let measure = {
            let (split, nav) = (self.lead.split.clone(), cx.entity_id());
            canvas(
                move |bounds, window, cx| {
                    let row = f32::from(bounds.size.width) / Self::css_px(window);
                    if (split.get() - row).abs() > 0.5 {
                        split.set(row);
                        cx.defer(move |cx| cx.notify(nav));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        // A tab still waiting on its row keeps the spinner, not the tab's placeholder.
        let opened = self.lead_model(cx).is_some();
        let chat = match self.lead.chat.as_ref().filter(|_| opened) {
            Some(chat) => chat.view.clone().into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child(spinner(t))
                .into_any_element(),
        };
        if self.state.lead_panel_hidden {
            self.lead.stop_host();
        }
        let panel = (!self.state.lead_panel_hidden).then(|| {
            let extent = Extent {
                size: width,
                min: WIDTH_MIN,
                max: max_beside(self.lead.split.get()),
                grows: -1.0,
            };
            let this = cx.weak_entity();
            let resize = move |next, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.state.lead.width = next;
                    this.save();
                    cx.notify();
                });
            };
            let edge = tracked(
                "lead-panel-edge",
                splitter::keyed("lead-panel-edge", Axis::X, extent, resize, cx)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(zpx(-5.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, _| {
                            this.lead.resize_from = Some((width, f32::from(e.position.x)));
                        }),
                    )
                    .on_drag(ResizeLead, |_, _, _, cx| cx.new(|_| EmptyView)),
            );
            tracked(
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
                    .child(self.render_lead_panel(project, lead, cx))
                    .child(edge),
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
                .border_t_1()
                .border_color(t.edge_2)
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

    /// `useHostStats`: read every 3 s while the Host section shows.
    pub(super) fn host_stats(&mut self, cx: &mut Context<Self>) -> Option<HostStats> {
        if self.lead.host.is_none() {
            let (connection, io) = (self.connection.clone(), self.io.clone());
            let read = fetch(
                |c: std::sync::Arc<hyprlayer_client::client::RpcClient>, ()| async move {
                    c.host_stats().await
                },
            );
            let query = cx.new(|cx| Query::new((), &[], read, connection, io, cx));
            let observe = cx.observe(&query, |_, _, cx| cx.notify());
            let polled = query.downgrade();
            let poll = cx.spawn(async move |_, cx| loop {
                cx.background_executor().timer(HOST_POLL).await;
                if polled.update(cx, |q, cx| q.invalidate(cx)).is_err() {
                    return;
                }
            });
            self.lead.host = Some(HostPoll {
                query,
                _observe: observe,
                _poll: poll,
            });
        }
        let host = self.lead.host.as_ref()?;
        host.query.read(cx).last().cloned()
    }

    pub(super) fn host_dump(&self, cx: &App) -> serde_json::Value {
        let stats = self
            .lead
            .host
            .as_ref()
            .and_then(|h| h.query.read(cx).last().cloned());
        serde_json::json!(stats.map(|s| serde_json::json!({
            "cores": s.cpus,
            "meters": s.cpu_percent.is_some(),
        })))
    }

    /// The mounted chat's rows, as its view drew them.
    pub(super) fn chat_dump(&self, cx: &App) -> serde_json::Value {
        let rows = self
            .lead
            .chat
            .as_ref()
            .filter(|_| self.lead.mounted())
            .and_then(|chat| Some(kinds::get(SESSION, cx)?.dump(&chat.view, cx)))
            .map(|dump| dump["rows"].clone());
        rows.unwrap_or(serde_json::Value::Null)
    }

    pub(super) fn question_dump(&self, cx: &App) -> Option<String> {
        self.lead
            .question
            .as_ref()
            .map(|q| q.read(cx).request_id().to_string())
    }
}
