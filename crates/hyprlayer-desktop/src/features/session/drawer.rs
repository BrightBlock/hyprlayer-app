use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task as GpuiTask, WeakEntity, Window, div,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{Harness, PtyAgent, Session, SessionOrigin, SessionState};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::button::{Variant, button, sm};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::live;
use super::model::SessionModel;
use super::store;
use super::subagents::{self, Ask, Spawned};
use super::tools::{self as fleet, Naming};
use crate::connection::Connection;
use crate::events::Topic;
use crate::format;
use crate::format::session_title;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::query::{Query, fetch};
use crate::services::agent_title;
use crate::tabs::tree::{SESSION, TabSpec};

/// The sessions whose drawer is expanded, which the shell seeds from and saves to the host's state.
#[derive(Clone, Debug, Default)]
pub struct Expanded(pub BTreeSet<String>);

impl Global for Expanded {}

fn is_expanded(session: &str, cx: &App) -> bool {
    cx.try_global::<Expanded>()
        .is_some_and(|e| e.0.contains(session))
}

fn set_expanded(session: &str, expanded: bool, cx: &mut App) {
    let mut next = cx.try_global::<Expanded>().cloned().unwrap_or_default();
    match expanded {
        true => next.0.insert(session.to_string()),
        false => next.0.remove(session),
    };
    cx.set_global(next);
}

/// The lists the drawer reads the spawned agents from.
pub struct Sources {
    pub nav: WeakEntity<Navigation>,
    pub connection: Entity<Connection>,
    pub io: Io,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub ptys: Entity<Query<(), Vec<PtyAgent>>>,
}

impl Global for Sources {}

#[derive(Clone, Debug, PartialEq)]
enum Open {
    /// A run inside this session's own turn, which opens in place on its latest calls.
    Run(Vec<String>),
    Tab {
        workstream: String,
        spec: Box<TabSpec>,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    key: String,
    title: String,
    workstream: Option<String>,
    harness: String,
    step: String,
    since: Option<f64>,
    ask: Option<Ask>,
    open: Open,
    /// Where `Answer` goes, when that is not where the row goes: this transcript's permission card.
    answer: Option<String>,
}

pub enum DrawerEvent {
    ShowAsk(String),
}

fn listed(cx: &App) -> impl Iterator<Item = &Session> {
    cx.try_global::<Sources>()
        .and_then(|s| s.sessions.read(cx).last())
        .into_iter()
        .flatten()
        .map(|a| &a.session)
}

fn ptys(cx: &App) -> &[PtyAgent] {
    cx.try_global::<Sources>()
        .and_then(|s| s.ptys.read(cx).last())
        .map_or(&[][..], Vec::as_slice)
}

fn is_child(child: &Session, parents: &BTreeSet<String>) -> bool {
    child.origin == SessionOrigin::Agent
        && child
            .parent_session_id
            .as_ref()
            .is_some_and(|p| parents.contains(p))
}

fn spawned_by<'a>(parents: &'a BTreeSet<String>, cx: &'a App) -> impl Iterator<Item = &'a Session> {
    listed(cx).filter(move |s| is_child(s, parents) && s.archived_at.is_none())
}

fn workstream_title(id: &str, cx: &App) -> Option<String> {
    cx.try_global::<crate::services::Services>()
        .and_then(|s| s.workstream(id, cx))
        .map(|w| w.item.title)
}

fn busy(session: &Session) -> bool {
    session.working || awaiting(session.state)
}

/// A workstream's every session, ended ones included.
pub type History = Query<String, Vec<Session>>;

pub fn history(workstream: String, cx: &mut App) -> Option<Entity<History>> {
    if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
        return Some(services.workstream_sessions(&workstream, cx));
    }
    let (connection, io) = cx
        .try_global::<Sources>()
        .map(|s| (s.connection.clone(), s.io.clone()))?;
    Some(cx.new(|cx| {
        Query::new(
            workstream.clone(),
            &[Topic::Sessions, Topic::ActiveSessions],
            fetch(|c: Arc<RpcClient>, ws: String| async move { c.list_sessions(ws).await }),
            connection,
            io,
            cx,
        )
        .with_scope(crate::events::for_workstream(workstream))
    }))
}

/// What the drawer holds of `session`'s spawns, which the transcript leaves to it. `past` knows
/// the children that left the live list.
pub fn spawned(session: &str, past: &[Session], cx: &App) -> Spawned {
    let parents = BTreeSet::from([session.to_string()]);
    let (mut running, mut ended) = (BTreeSet::new(), BTreeMap::new());
    let gone = past
        .iter()
        .filter(|s| is_child(s, &parents) && !busy(s))
        .filter(|s| !listed(cx).any(|live| live.id == s.id));
    for child in spawned_by(&parents, cx).chain(gone) {
        match busy(child) {
            true => {
                running.insert(child.id.clone());
            }
            false => {
                let took =
                    (child.ended_at.or(child.last_active_at)).map(|end| end - child.started_at);
                let outcome = subagents::ended(child.state);
                ended.insert(child.id.clone(), subagents::Ended { outcome, took });
            }
        }
    }
    running.extend(subagents::pty_spawned_by(ptys(cx), &parents).map(|a| a.terminal_id.clone()));
    Spawned { running, ended }
}

#[derive(Default)]
pub struct Drawer {
    model: Option<Entity<SessionModel>>,
    /// Unknown until the session row is read, and the drawer stays empty until it is.
    lead: Option<bool>,
    harness: Option<Harness>,
    workstream: Option<String>,
    lead_rows: Option<(Entity<History>, Subscription)>,
    root: String,
    rows: Vec<Row>,
    /// The key of the run opened on its calls.
    detail: Option<String>,
    /// The key of the row whose step changed last, which the strip's ticker shows.
    latest: Option<String>,
    /// The spawned sessions' transcripts, held open while they run.
    spawned: HashMap<String, (Entity<SessionModel>, Subscription)>,
    _tick: Option<GpuiTask<()>>,
    _sources: Vec<Subscription>,
    _model: Option<Subscription>,
}

impl EventEmitter<DrawerEvent> for Drawer {}

fn awaiting(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion
    )
}

impl Drawer {
    pub fn new(root: String, cx: &mut Context<Self>) -> Self {
        let sources = cx
            .try_global::<Sources>()
            .map(|s| (s.sessions.clone(), s.ptys.clone()));
        let mut subscriptions: Vec<Subscription> = sources
            .into_iter()
            .flat_map(|(sessions, ptys)| {
                [
                    cx.observe(&sessions, |this, _, cx| this.refresh(cx)),
                    cx.observe(&ptys, |this, _, cx| this.refresh(cx)),
                ]
            })
            .collect();
        subscriptions.extend(
            cx.try_global::<crate::services::Services>()
                .map(|s| s.workstreams.clone())
                .map(|workstreams| cx.observe(&workstreams, |this, _, cx| this.refresh(cx))),
        );
        subscriptions.push(cx.observe_global::<Expanded>(|this, cx| {
            this.retick(cx);
            cx.notify();
        }));
        Self {
            root,
            _sources: subscriptions,
            ..Self::default()
        }
    }

    pub fn follow(&mut self, model: Option<Entity<SessionModel>>, cx: &mut Context<Self>) {
        self._model = model.as_ref().map(|m| {
            let mut last_rev = m.read(cx).structural_rev();
            cx.observe(m, move |this, m, cx| {
                let rev = m.read(cx).structural_rev();
                if rev != last_rev {
                    last_rev = rev;
                    this.refresh(cx);
                }
            })
        });
        self.lead = None;
        self.harness = None;
        self.workstream = None;
        self.lead_rows = None;
        self.model = model;
        self.spawned.clear();
        self.latest = None;
        self.detail = None;
        self.refresh(cx);
    }

    pub fn set_session(&mut self, session: &Session, cx: &mut Context<Self>) {
        self.lead = Some(session.lead);
        self.harness = Some(session.harness);
        if self.workstream.as_ref() != Some(&session.workstream_id) || !session.lead {
            self.lead_rows = session
                .lead
                .then(|| history(session.workstream_id.clone(), cx))
                .flatten()
                .map(|rows| {
                    let follow = cx.observe(&rows, |this, _, cx| this.refresh(cx));
                    (rows, follow)
                });
        }
        self.workstream = Some(session.workstream_id.clone());
        self.refresh(cx);
    }

    fn parents(&self, session: &str, cx: &App) -> BTreeSet<String> {
        let earlier_leads = (self.lead_rows.iter())
            .filter_map(|(rows, _)| rows.read(cx).last())
            .flatten()
            .filter(|s| s.lead)
            .map(|s| s.id.clone());
        std::iter::once(session.to_string())
            .chain(earlier_leads)
            .collect()
    }

    fn elsewhere(&self, workstream: &str, cx: &App) -> Option<String> {
        (self.workstream.as_deref() != Some(workstream))
            .then(|| workstream_title(workstream, cx))
            .flatten()
    }

    /// Expands on the run `tool` launched, when the drawer holds it.
    pub fn reveal(&mut self, tool: &str, cx: &mut Context<Self>) -> bool {
        let held = self.rows.iter().any(|r| r.key == tool);
        if let (true, Some(session)) = (held, self.session_id(cx)) {
            self.detail = Some(tool.to_string());
            set_expanded(&session, true, cx);
            cx.notify();
        }
        held
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn session_id(&self, cx: &App) -> Option<String> {
        self.model.as_ref().map(|m| m.read(cx).id().to_string())
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let session = self.session_id(cx).filter(|_| self.lead.is_some());
        let rows = match &session {
            Some(session) => {
                let parents = self.parents(session, cx);
                let children = self.hold_spawned(&parents, cx);
                let mut rows = self.own_runs(cx);
                rows.extend(children.iter().map(|s| self.session_row(s, cx)));
                rows.extend(self.pty_rows(&parents, cx));
                rows
            }
            None => {
                self.spawned.clear();
                Vec::new()
            }
        };
        let moved = rows
            .iter()
            .rev()
            .find(|r| {
                !self
                    .rows
                    .iter()
                    .any(|old| old.key == r.key && old.step == r.step)
            })
            .map(|r| r.key.clone());
        let latest = moved
            .or_else(|| self.latest.take())
            .filter(|key| rows.iter().any(|r| &r.key == key));
        self.latest = latest;
        if rows != self.rows {
            self.rows = rows;
            cx.notify();
        }
        self.retick(cx);
    }

    /// The sessions this one spawned that are working or waiting, their transcripts held.
    fn hold_spawned(&mut self, parents: &BTreeSet<String>, cx: &mut Context<Self>) -> Vec<Session> {
        let mut children: Vec<Session> = spawned_by(parents, cx)
            .filter(|s| busy(s))
            .cloned()
            .collect();
        children.sort_by(|a, b| a.started_at.total_cmp(&b.started_at));
        let held = self.spawned.len();
        self.spawned
            .retain(|id, _| children.iter().any(|c| &c.id == id));
        if self.spawned.len() < held {
            live::released(cx);
        }
        for child in &children {
            if self.spawned.contains_key(&child.id) {
                continue;
            }
            if let Some(model) = live::restore(child, cx) {
                let mut last_rev = model.read(cx).structural_rev();
                let follow = cx.observe(&model, move |this, m, cx| {
                    let rev = m.read(cx).structural_rev();
                    if rev != last_rev {
                        last_rev = rev;
                        this.refresh(cx);
                    }
                });
                self.spawned.insert(child.id.clone(), (model, follow));
            }
        }
        children
    }

    fn own_runs(&self, cx: &App) -> Vec<Row> {
        let titles = |id: &str| agent_title(id, cx);
        let Some(entry) = self.model.as_ref().and_then(|m| m.read(cx).entry()) else {
            return Vec::new();
        };
        let harness = entry.harness.or(self.harness);
        let naming = Naming {
            harness,
            mcp_servers: &entry.view.mcp_servers,
            cwd: Some(&self.root),
            titles: Some(&titles),
        };
        subagents::runs(entry, naming)
            .into_iter()
            .map(|run| Row {
                key: run.tool_use_id,
                title: run.title,
                workstream: None,
                harness: harness.unwrap_or_default().as_str().into(),
                step: run.step,
                since: run.started,
                answer: run.ask.as_ref().and_then(|(item, _)| item.clone()),
                ask: run.ask.map(|(_, ask)| ask),
                open: Open::Run(run.steps),
            })
            .collect()
    }

    fn session_row(&self, session: &Session, cx: &App) -> Row {
        let titles = |id: &str| agent_title(id, cx);
        let entry = self
            .spawned
            .get(&session.id)
            .and_then(|(m, _)| m.read(cx).entry());
        let needs = awaiting(session.state) || entry.is_some_and(|e| store::is_awaiting(&e.view));
        let ask = needs.then(|| {
            entry.map_or_else(Ask::question, |e| {
                subagents::session_ask(e, fleet::naming(e, &titles))
            })
        });
        let step = entry.map_or_else(
            || "starting…".into(),
            |e| fleet::working_line(&e.view.items, fleet::naming(e, &titles)),
        );
        let title = session_title(session);
        Row {
            key: session.id.clone(),
            workstream: self.elsewhere(&session.workstream_id, cx),
            harness: session.harness.as_str().into(),
            step,
            since: Some(session.started_at),
            ask,
            answer: None,
            open: Open::Tab {
                workstream: session.workstream_id.clone(),
                spec: Box::new(TabSpec {
                    kind: SESSION.into(),
                    key: Some(session.id.clone()),
                    title: title.clone(),
                    origin: Some(session.origin),
                    ..Default::default()
                }),
            },
            title,
        }
    }

    fn pty_rows(&self, parents: &BTreeSet<String>, cx: &App) -> Vec<Row> {
        let agents = ptys(cx);
        subagents::pty_spawned_by(agents, parents)
            .map(|agent| {
                let spec = crate::tabs::seed::pty_tab(agent.clone());
                Row {
                    key: agent.terminal_id.clone(),
                    title: spec.title.clone(),
                    workstream: self.elsewhere(&agent.workstream_id, cx),
                    harness: agent.engine_id.clone(),
                    step: agent.activity.as_deref().map_or_else(
                        || "running in a terminal".into(),
                        |a| a.split_whitespace().collect::<Vec<_>>().join(" "),
                    ),
                    since: agent.turn_started_at,
                    ask: subagents::pty_ask(agent.state),
                    answer: None,
                    open: Open::Tab {
                        workstream: agent.workstream_id.clone(),
                        spec: Box::new(spec),
                    },
                }
            })
            .collect()
    }

    /// The elapsed column ticks only while it shows.
    fn retick(&mut self, cx: &mut Context<Self>) {
        let ticking =
            !self.rows.is_empty() && self.session_id(cx).is_some_and(|s| is_expanded(&s, cx));
        match (ticking, self._tick.is_some()) {
            (true, false) => {
                self._tick = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }))
            }
            (false, true) => self._tick = None,
            _ => {}
        }
    }

    fn open(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        match &row.open {
            Open::Run(_) => {
                self.detail = match self.detail.as_ref() == Some(&row.key) {
                    true => None,
                    false => Some(row.key.clone()),
                };
                cx.notify();
            }
            Open::Tab { workstream, spec } => {
                let (workstream, spec) = (workstream.clone(), spec.as_ref().clone());
                if let Some(nav) = cx.try_global::<Sources>().and_then(|s| s.nav.upgrade()) {
                    nav.update(cx, |n, cx| n.reveal_tab(&workstream, spec, cx));
                }
            }
        }
    }

    fn answer(&mut self, index: usize, cx: &mut Context<Self>) {
        match self.rows.get(index).and_then(|r| r.answer.clone()) {
            Some(item) => cx.emit(DrawerEvent::ShowAsk(item)),
            None => self.open(index, cx),
        }
    }

    fn ticker(&self) -> Option<String> {
        let working = || self.rows.iter().filter(|r| r.ask.is_none());
        let row = working()
            .find(|r| Some(&r.key) == self.latest.as_ref())
            .or_else(|| working().next_back())
            .or_else(|| self.rows.last())?;
        let step = row.ask.as_ref().map_or_else(|| row.step.clone(), Ask::line);
        Some(format!("{} · {step}", row.title))
    }

    fn counts(&self) -> (String, Option<String>) {
        let needy = self.rows.iter().filter(|r| r.ask.is_some()).count();
        subagents::counts(self.rows.len(), needy)
    }

    /// `null` with no subagents.
    pub fn dump(&self, cx: &App) -> Value {
        if self.rows.is_empty() {
            return Value::Null;
        }
        let (agents, needs) = self.counts();
        json!({
            "expanded": self.session_id(cx).is_some_and(|s| is_expanded(&s, cx)),
            "agents": agents,
            "needsYou": needs,
            "ticker": self.ticker(),
            "rows": self.rows.iter().map(|r| json!({
                "title": r.title,
                "workstream": r.workstream,
                "harness": r.harness,
                "step": r.step,
                "ask": r.ask.as_ref().map(Ask::line),
                "open": matches!(&r.open, Open::Run(_)) && self.detail.as_ref() == Some(&r.key),
                "timed": r.since.is_some(),
            })).collect::<Vec<_>>(),
        })
    }

    fn strip(&self, session: String, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = tokens(cx);
        let (agents, needs) = self.counts();
        let dots = self.rows.iter().map(|r| dot(r, &t));
        tracked(
            "drawer:strip",
            div()
                .id("drawer:strip")
                .relative()
                .h(zpx(30.))
                .flex()
                .items_center()
                .gap(zpx(10.))
                .pl(zpx(12.))
                .pr(zpx(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .on_click(cx.listener(move |_, _, _, cx| set_expanded(&session, true, cx)))
                .child(div().flex().flex_shrink_0().gap(zpx(3.)).children(dots))
                .child(
                    div()
                        .flex_shrink_0()
                        .typed(Type::Meta)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink_2)
                        .child(agents),
                )
                .when_some(needs, |el, needs| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .text_color(t.warn_ink)
                            .child(format!("· {needs}")),
                    )
                })
                .child(mono(div().flex_1().min_w_0().truncate(), &t).children(self.ticker()))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronUp, Size::Sm)),
                ),
        )
        .into_any_element()
    }

    fn panel(&self, session: String, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = tokens(cx);
        let needy = self.rows.iter().filter(|r| r.ask.is_some()).count();
        let summary = std::iter::once(format!("{} running", self.rows.len()))
            .chain(self.counts().1.filter(|_| needy > 0))
            .collect::<Vec<_>>()
            .join(" · ");
        let minimize = tracked(
            "drawer:minimize",
            div()
                .id("drawer:minimize")
                .relative()
                .size(zpx(26.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .rounded(zpx(3.))
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(cx.listener(move |_, _, _, cx| set_expanded(&session, false, cx)))
                .child(icon(Key::ChevronDown, Size::Sm)),
        );
        let header = div()
            .h(zpx(34.))
            .flex()
            .items_center()
            .gap(zpx(10.))
            .pl(zpx(12.))
            .pr(zpx(8.))
            .child(
                div()
                    .typed(Type::Meta)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child("Agents"),
            )
            .child(mono(div().min_w_0().truncate(), &t).child(summary))
            .child(div().flex_1())
            .child(minimize);
        let now = format::now_ms();
        let rows: Vec<gpui::AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .flat_map(|(i, row)| {
                let detail = match &row.open {
                    Open::Run(steps) if self.detail.as_ref() == Some(&row.key) => {
                        Some(detail(i, steps, &t))
                    }
                    _ => None,
                };
                std::iter::once(self.row(i, row, now, cx)).chain(detail)
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .id("drawer:rows")
                    .max_h(zpx(214.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .px(zpx(6.))
                    .pb(zpx(6.))
                    .children(rows),
            )
            .into_any_element()
    }

    fn row(&self, i: usize, row: &Row, now: f64, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = tokens(cx);
        let id = format!("drawer:row:{i}");
        let needs = row.ask.is_some();
        let step = match &row.ask {
            Some(ask) => div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap(zpx(4.))
                .typed(Type::UiSm)
                .text_color(t.warn_ink)
                .child(div().flex_shrink_0().child(ask.words.clone()))
                .children(ask.code.clone().map(|code| {
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(fonts::mono().family)
                        .child(code)
                })),
            None => mono(div().flex_1().min_w_0().truncate(), &t).child(row.step.clone()),
        };
        let trailing = match needs {
            true => {
                let id = format!("drawer:answer:{i}");
                tracked(
                    id.clone(),
                    sm(button(
                        SharedString::from(id),
                        "Answer",
                        Variant::Primary,
                        Ground::Panel,
                        cx,
                    ))
                    .flex_shrink_0()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.answer(i, cx);
                    })),
                )
                .into_any_element()
            }
            false => mono(div().w(zpx(52.)).flex().flex_shrink_0().justify_end(), &t)
                .children(row.since.map(|since| format::stopwatch(now - since)))
                .into_any_element(),
        };
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .h(zpx(if needs { 34. } else { 32. }))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(zpx(10.))
                .px(zpx(6.))
                .rounded(zpx(3.))
                .cursor_pointer()
                .map(|el| match needs {
                    true => el.bg(t.warn.opacity(0.12)),
                    false => el.hover(move |s| s.bg(t.panel_2)),
                })
                .on_click(cx.listener(move |this, _, _, cx| this.open(i, cx)))
                .child(
                    div()
                        .w(zpx(14.))
                        .flex()
                        .flex_shrink_0()
                        .justify_center()
                        .child(dot(row, &t)),
                )
                .child(
                    div()
                        .w(zpx(190.))
                        .min_w(zpx(80.))
                        .flex()
                        .items_baseline()
                        .gap(zpx(6.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w_full()
                                .truncate()
                                .typed(Type::Ui)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(row.title.clone()),
                        )
                        .children(
                            row.workstream
                                .clone()
                                .map(|ws| mono(div().min_w_0().truncate(), &t).child(ws)),
                        ),
                )
                .child(
                    mono(div().w(zpx(64.)).flex_shrink_0().truncate(), &t)
                        .child(row.harness.clone()),
                )
                .child(step)
                .child(trailing),
        )
        .into_any_element()
    }
}

/// An opened run's latest calls, under its row.
fn detail(i: usize, steps: &[String], t: &Tokens) -> gpui::AnyElement {
    let id = format!("drawer:detail:{i}");
    let none = steps.is_empty().then(|| "no calls yet".to_string());
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(zpx(2.))
            .pl(zpx(30.))
            .pr(zpx(6.))
            .py(zpx(4.))
            .children(
                steps
                    .iter()
                    .cloned()
                    .chain(none)
                    .map(|step| mono(div().min_w_0().truncate(), t).child(step)),
            ),
    )
    .into_any_element()
}

fn mono(el: gpui::Div, t: &Tokens) -> gpui::Div {
    el.typed(Type::Meta)
        .font_family(fonts::mono().family)
        .text_color(t.ink_dim)
}

fn dot(row: &Row, t: &Tokens) -> gpui::Div {
    let tone: Hsla = match row.ask {
        Some(_) => t.warn,
        None => t.info,
    };
    hyprlayer_ui::dot::dot(tone, 7.)
}

impl Render for Drawer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let session = self.session_id(cx).filter(|_| !self.rows.is_empty());
        div().when_some(session, |el, session| {
            let body = match is_expanded(&session, cx) {
                true => self.panel(session, cx),
                false => self.strip(session, cx),
            };
            el.child(tracked(
                "drawer",
                div()
                    .id("drawer")
                    .relative()
                    .overflow_hidden()
                    .rounded_t(zpx(7.))
                    .bg(t.panel)
                    .border_b_1()
                    .border_color(t.edge)
                    .child(body),
            ))
        })
    }
}
