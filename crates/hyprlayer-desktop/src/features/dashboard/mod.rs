//! Home (`routes/Dashboard.tsx` and `Observatory.tsx`): the knowledge graph behind the greeting,
//! the search, the stat pills, the Live now and Latest activity panels and the graph's pins;
//! `FirstRunBlank` while there are no projects, and the Discover dialog.

mod discover;
mod first_run;
pub(crate) mod fleet;
mod graph;
mod knowledge_graph;
pub(crate) mod model;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AbsoluteLength, AnyElement, App, AppContext as _, Context, Div, Entity, EntityId, FontWeight,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, Stateful, StatefulInteractiveElement, Styled as _, StyledText, Subscription,
    Task, WeakEntity, Window, div, linear_color_stop, linear_gradient, px, relative, rems,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::index::indexer::{QueryResult, SortKey, ThoughtQuery};
use hyprlayer_core::runtime::projects::BootstrapResult;
use hyprlayer_core::runtime::setup::SetupStatus;
use hyprlayer_models::{PtyAgent, Stage};
use hyprlayer_ui::button::ButtonFrame;
use hyprlayer_ui::dot::pulsing as dot;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::note;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, title};
use serde_json::{Value, json};

use self::discover::{Discover, Recents};
use self::fleet::{Activity, Picked};
use self::knowledge_graph::KnowledgeGraph;
use self::model::{
    Badge, Card, Detail, FirstRun, Graph, Home, Inputs, Panels, Pills, Pin, Row, Tone,
};
use crate::connection::{Connection, Notice};
use crate::events::Topic;
use crate::features::session::model::SessionModel;
use crate::features::session::tab::SessionTab;
use crate::io::Io;
use crate::keymap;
use crate::navigation::{Navigation, Route};
use crate::query::{Query, fetch};
use crate::settings_store::Settings;

const GRAPH_DOC_LIMIT: u32 = 200;
static NO_DOCS: QueryResult = QueryResult {
    total: 0,
    items: Vec::new(),
    projects: 0,
    unread: 0,
};
const FILL_WAIT: Duration = Duration::from_millis(400);
const SPINNER_WAIT: Duration = Duration::from_millis(700);
/// `useSlowNow`'s interval.
const SLOW_NOW: Duration = Duration::from_secs(30);
/// Tailwind's `lg:`, in zoomed CSS pixels of the window's content.
const WIDE: f32 = 1024.0;
const LIVE_MAX_H: f32 = 200.0;
const MAC: bool = cfg!(target_os = "macos");
/// Where each pin sits: the band above the search or the one under the pills, and (left, top)
/// fractions of that band, so a pin never lands on the search, the pills or the no-docs note.
const PIN_SLOTS: [(Band, f32, f32); 3] = [
    (Band::Upper, 0.57, 0.5),
    (Band::Lower, 0.22, 0.35),
    (Band::Lower, 0.68, 0.7),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Band {
    Upper,
    Lower,
}
/// `PANEL_SCRIM`'s stops: (position, surface opacity).
const SCRIM: [(f32, f32); 8] = [
    (0.0, 0.0),
    (0.15, 0.06),
    (0.30, 0.22),
    (0.45, 0.43),
    (0.60, 0.65),
    (0.75, 0.84),
    (0.90, 0.97),
    (1.0, 1.0),
];

pub use crate::navigation::AddProjectMode as Mode;

pub fn add_project(
    nav: &mut Navigation,
    mode: Mode,
    url: Option<String>,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) {
    nav.add_project(mode, url, window, cx);
}

fn open_onboarding(_: &mut Navigation, cx: &mut Context<Navigation>) {
    cx.emit(crate::navigation::NavEvent::OpenSetup(
        hyprlayer_client::setup::SetupStart::Unfinished,
    ));
}

/// `/library?doc=<id>`.
fn open_doc(nav: &mut Navigation, id: &str, cx: &mut Context<Navigation>) {
    nav.land_doc(id.to_string(), None, cx);
}

pub struct Dashboard {
    nav: WeakEntity<Navigation>,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    setup_status: Entity<Query<(), Option<SetupStatus>>>,
    docs: Entity<Query<(), QueryResult>>,
    ptys: Entity<Query<(), Vec<PtyAgent>>>,
    graph: Graph,
    pub(crate) knowledge: Entity<KnowledgeGraph>,
    open: HashMap<String, Picked>,
    models: HashMap<EntityId, Subscription>,
    /// `useSlowNow`: set when Home shows and on each tick.
    now: f64,
    /// Home was left, so its next render starts from a fresh `now`, as a remount does.
    away: bool,
    ticks: u64,
    wide: bool,
    /// Reduced motion: `animate-pulse` holds still.
    still: bool,
    /// What the last frame painted, for the dump.
    shown: Option<Home>,
    first_run: Option<FirstRun>,
    last_setup_steps: Option<Vec<String>>,
    held_for_setup: bool,
    fill_waited: bool,
    spinner_due: bool,
    _spinner_wait: Option<Task<()>>,
    recents: Entity<Recents>,
    /// The open Discover dialog, for the dump.
    discover: Option<WeakEntity<Discover>>,
    _nav: Subscription,
    _tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

use crate::format::now_ms;

pub fn new(
    connection: &Entity<Connection>,
    io: &Io,
    settings: &Entity<Settings>,
    ptys: &Entity<Query<(), Vec<PtyAgent>>>,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) -> Entity<Dashboard> {
    let nav = cx.entity();
    let bootstrap = settings.read(cx).bootstrap.clone();
    let (connection, io, ptys) = (connection.clone(), io.clone(), ptys.clone());
    cx.new(|cx| Dashboard::new(nav, bootstrap, ptys, connection, io, window, cx))
}

impl Dashboard {
    fn new(
        nav_entity: Entity<Navigation>,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        ptys: Entity<Query<(), Vec<PtyAgent>>>,
        connection: Entity<Connection>,
        io: Io,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let nav = nav_entity.downgrade();
        let setup_status = cx
            .global::<crate::services::Services>()
            .setup_status
            .clone();
        let docs = {
            let (connection, io) = (connection.clone(), io.clone());
            let read = fetch(|c: Arc<RpcClient>, ()| async move {
                c.query_docs(ThoughtQuery {
                    sort: SortKey::Mtime,
                    limit: Some(GRAPH_DOC_LIMIT),
                    ..Default::default()
                })
                .await
            });
            cx.new(|cx| Query::new((), &[Topic::Docs], read, connection, io, cx))
        };
        let recents = cx.new(|cx| Recents::new(connection.clone(), io.clone(), cx));
        let subscriptions = vec![
            cx.observe(&bootstrap, |this, _, cx| {
                this.show_graph(cx);
                cx.notify();
            }),
            cx.observe(&setup_status, |this, _, cx| {
                let next = this
                    .current_setup_status(cx)
                    .map(|s| model::setup_steps(Some(s)));
                if next != this.last_setup_steps {
                    this.last_setup_steps = next;
                    cx.notify();
                }
            }),
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                if matches!(notice, Notice::Connected) && !this.fill_waited {
                    this.wait_for_spinner(cx);
                    this.wait_for_fill(cx);
                }
            }),
            cx.observe(&ptys, |_, _, cx| cx.notify()),
            cx.observe(&docs, |this, docs, cx| {
                let items = docs.read(cx).last().map_or(&[][..], |r| r.items.as_slice());
                let graph = model::build_graph(items);
                if graph != this.graph {
                    this.graph = graph;
                    this.show_graph(cx);
                    cx.notify();
                } else if this.shown.is_none() {
                    cx.notify();
                }
            }),
        ];
        // Register without reading `nav_entity` during `Navigation::new` (#340).
        let _nav = cx.observe(&nav_entity, |this, nav, cx| this.on_nav(&nav, cx));
        let knowledge = {
            let nav = nav.clone();
            cx.new(|cx| KnowledgeGraph::new(nav, window, cx))
        };
        let mut this = Self {
            nav,
            bootstrap,
            setup_status,
            docs,
            ptys,
            graph: Graph::default(),
            knowledge,
            open: HashMap::new(),
            models: HashMap::new(),
            now: now_ms(),
            away: false,
            ticks: 0,
            wide: false,
            still: false,
            shown: None,
            first_run: None,
            last_setup_steps: None,
            held_for_setup: false,
            fill_waited: false,
            spinner_due: false,
            _spinner_wait: None,
            recents,
            discover: None,
            _nav,
            _tick: None,
            _subscriptions: subscriptions,
        };
        this.sync_tick(true, cx);
        this.wait_for_spinner(cx);
        this
    }

    fn sync_tick(&mut self, on_home: bool, cx: &mut Context<Self>) {
        if !on_home {
            self._tick = None;
            return;
        }
        if self._tick.is_some() {
            return;
        }
        self._tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SLOW_NOW).await;
                let ticked = this.update(cx, |this, cx| {
                    this.now = now_ms();
                    this.ticks += 1;
                    cx.notify();
                });
                if ticked.is_err() {
                    return;
                }
            }
        }));
    }

    /// Follows route transitions and every open session's model, re-picking only on change.
    fn on_nav(&mut self, nav: &Entity<Navigation>, cx: &mut Context<Self>) {
        let (on_home, models) = {
            let n = nav.read(cx);
            (n.route == Route::Home, open_models(n, cx))
        };
        if on_home && std::mem::take(&mut self.away) {
            self.now = now_ms();
            self.knowledge.update(cx, |k, cx| k.remount(cx));
        }
        self.away |= !on_home;
        self.sync_tick(on_home, cx);
        self.knowledge.update(cx, |k, cx| k.set_active(on_home, cx));
        self.sync_models(models, cx);
    }

    fn sync_models(&mut self, models: Vec<Entity<SessionModel>>, cx: &mut Context<Self>) {
        let ids: HashSet<EntityId> = models.iter().map(|m| m.entity_id()).collect();
        self.models.retain(|id, _| ids.contains(id));
        for model in models {
            self.models
                .entry(model.entity_id())
                .or_insert_with(|| cx.observe(&model, |this, _, cx| this.repick(cx)));
        }
    }

    fn repick(&mut self, cx: &mut Context<Self>) {
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        let open = {
            let nav = nav.read(cx);
            if nav.route != Route::Home {
                return;
            }
            picks(nav, cx)
        };
        if open != self.open {
            self.open = open;
            cx.notify();
        }
    }

    pub fn hold_for_setup(&mut self, held: bool, cx: &mut Context<Self>) {
        if self.held_for_setup != held {
            self.held_for_setup = held;
            cx.notify();
        }
    }

    fn wait_for_spinner(&mut self, cx: &mut Context<Self>) {
        self._spinner_wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SPINNER_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                this.spinner_due = true;
                cx.notify();
            });
        }));
    }

    fn wait_for_fill(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILL_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                this.fill_waited = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn waiting(&self, first_run: bool, nav: &Navigation, cx: &App) -> bool {
        if first_run {
            return self.held_for_setup;
        }
        if self.shown.is_some() {
            return false;
        }
        if self.bootstrap.read(cx).last().is_none() {
            return self.held_for_setup;
        }
        let (docs, items) = (self.docs.read(cx), nav.workstreams.read(cx));
        let read = (docs.last().is_some() || docs.error().is_some())
            && (items.last().is_some() || items.error().is_some());
        !read && !self.fill_waited
    }

    pub fn has_no_docs(&self, cx: &App) -> bool {
        (self.docs.read(cx).last()).is_some_and(|docs| docs.total == 0)
    }

    fn current_setup_status<'a>(&self, cx: &'a App) -> Option<&'a SetupStatus> {
        let q = self.setup_status.read(cx);
        if q.error().is_some() {
            return None;
        }
        q.last().and_then(Option::as_ref)
    }

    /// The docs' graph, or `EMPTY_GRAPH` before thoughts are set up.
    fn show_graph(&mut self, cx: &mut Context<Self>) {
        let setup = model::setup(self.bootstrap.read(cx).last().map(|b| &b.config));
        let graph = if setup {
            Graph::default()
        } else {
            self.graph.clone()
        };
        self.knowledge.update(cx, |k, cx| k.set_graph(graph, cx));
    }

    pub fn dump(&self, cx: &App) -> Value {
        let discover = (self.discover.as_ref())
            .and_then(WeakEntity::upgrade)
            .map(|d| d.read(cx).dump());
        let live_badge = self
            .shown
            .as_ref()
            .and_then(|h| h.panels.as_ref())
            .filter(|p| !p.live.is_empty())
            .map(|p| live_panel_badge(p.live.len()));
        let running_pill = self
            .shown
            .as_ref()
            .and_then(|h| h.pills.as_ref())
            .filter(|p| p.agents_live > 0)
            .map(|p| running_pill_text(p.agents_live));
        json!({
            "ticks": self.ticks,
            "wide": self.wide,
            "home": self.shown,
            "liveBadge": live_badge,
            "runningPill": running_pill,
            "firstRun": self.first_run,
            "graph": self.knowledge.read(cx).dump(),
            "discover": discover,
            "recents": self.recents.read(cx).dump(),
        })
    }
}

pub(crate) fn open_models(nav: &Navigation, cx: &App) -> Vec<Entity<SessionModel>> {
    nav.tab_views()
        .into_iter()
        .filter_map(SessionTab::of)
        .filter_map(|tab| tab.read(cx).model().cloned())
        .collect()
}

/// `usePtyAgents(null)`: every PTY agent the server lists, for the fleet's fold.
pub(crate) fn ptys<'a>(nav: &Navigation, cx: &'a App) -> &'a [PtyAgent] {
    let query = &nav.dashboard.read(cx).ptys;
    query.read(cx).last().map_or(&[][..], Vec::as_slice)
}

/// The open entries' picks, each classified with its registry row's goal brief.
pub(crate) fn picks(nav: &Navigation, cx: &App) -> HashMap<String, Picked> {
    let registry = nav.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
    let models = open_models(nav, cx);
    let entries = models.iter().filter_map(|m| m.read(cx).entry()).map(|e| {
        let goal = registry
            .iter()
            .find(|a| a.session.id == e.id)
            .and_then(|a| a.session.goal.as_ref());
        (e, goal)
    });
    fleet::pick(entries, &|id| crate::services::agent_title(id, cx))
}

pub(crate) fn running_agents(nav: &Navigation, cx: &App) -> Option<usize> {
    let views = nav.workstreams.read(cx).current(cx)?;
    let open = picks(nav, cx);
    let ptys = nav
        .services
        .ptys
        .read(cx)
        .current(cx)
        .map_or(&[][..], Vec::as_slice);
    let registry = nav
        .sessions
        .read(cx)
        .current(cx)
        .map_or(&[][..], Vec::as_slice);
    Some(fleet::fold(views, &open, ptys, registry).counts.running)
}

fn stage_color(stage: Stage, t: &Tokens) -> Hsla {
    let s = &t.stages;
    match stage {
        Stage::General => s.working,
        Stage::Research => s.research,
        Stage::Plan => s.plan,
        Stage::Implement => s.implement,
        Stage::Validate => s.validate,
        Stage::Commit => s.commit,
        Stage::Ship => s.ship,
        Stage::Revise => s.revise,
    }
}

fn color(tone: Tone, t: &Tokens) -> Hsla {
    match tone {
        Tone::Edge => t.edge,
        Tone::Accent => t.accent,
        Tone::Attention => t.attention,
        Tone::Ok => t.ok,
        Tone::Bad => t.bad,
        Tone::Stage(stage) => stage_color(stage, t),
    }
}

fn bold(text: String, at: std::ops::Range<usize>, ink: Hsla) -> StyledText {
    let style = HighlightStyle {
        color: Some(ink),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    let at = (!at.is_empty()).then_some((at, style));
    StyledText::new(text).with_highlights(at)
}

/// A CSS `box-shadow` of black at `alpha`, in zoomed pixels.
/// A `bg-panel/N` fill that casts a shadow, made opaque: GPUI paints the shadow under the box
/// too, where CSS casts it outside only, so it would darken a translucent fill.
fn frosted(t: Tokens, alpha: f32) -> Hsla {
    t.surface.blend(t.panel.opacity(alpha))
}

/// `Button` at its default size: ghost, or the filled primary.
fn button(id: &'static str, primary: bool, ground: Ground, t: Tokens, cx: &App) -> ButtonFrame {
    if primary {
        return ButtonFrame::slanted(id, 30.0, false, cx)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(zpx(8.0))
            .px(zpx(12.0))
            .py(zpx(7.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::SEMIBOLD);
    }
    ButtonFrame::square_tab(id, false, t.edge.opacity(0.6))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(8.0))
        .px(zpx(12.0))
        .py(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .border_color(t.edge)
        .bg(t.fill(ground))
        .text_color(t.ink)
}

fn label(text: &str, t: Tokens) -> Div {
    div()
        .typed(Type::Label)
        .text_color(t.ink_dim)
        .child(text.to_uppercase())
}

/// `leading-prose` over `text-body`, truncated to whole pixels as `typed` does.
fn prose_line_height() -> gpui::Rems {
    let css = Type::Body.size().0 * 16.0 * 1.65;
    rems(
        if cfg!(windows) {
            css.round()
        } else {
            css.floor()
        } / 16.0,
    )
}

type Go = Arc<dyn Fn(&mut Navigation, &mut Window, &mut Context<Navigation>)>;

/// Runs `go` on the navigation when `el` is clicked.
fn on_click<E: StatefulInteractiveElement>(el: E, nav: &WeakEntity<Navigation>, go: Go) -> E {
    let nav = nav.clone();
    el.on_click(move |_, window, cx| {
        let go = go.clone();
        let _ = nav.update(cx, |n, cx| go(n, window, cx));
    })
}

fn open_workstream(id: String, session: Option<String>) -> Go {
    Arc::new(move |n, _, cx| n.open_agent(&id, session.as_deref(), cx))
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(nav) = self.nav.upgrade() else {
            return div().into_any_element();
        };
        let zoom = f32::from(window.rem_size()) / 16.0;
        self.wide = f32::from(window.viewport_size().width) / zoom >= WIDE;
        self.still = cx.reduce_motion();
        if let Some(e) = self.bootstrap.read(cx).error() {
            return div()
                .size_full()
                .p(zpx(32.0))
                .child(
                    div()
                        .p(zpx(12.0))
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.bad.opacity(0.3))
                        .bg(t.bad.opacity(0.1))
                        .typed(Type::Body)
                        .child(div().text_color(t.bad).child(e.message.clone()))
                        .children(
                            (e.remedy.clone())
                                .map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)),
                        ),
                )
                .into_any_element();
        }
        let overrides = (nav.read(cx).services.settings.read(cx).view())
            .map(|s| s.keybindings.overrides)
            .unwrap_or_default();
        let chord = |id: &str| {
            keymap::command(id)
                .and_then(|cmd| keymap::effective_chord(cmd, &overrides, MAC))
                .map(|c| keymap::format_chord(&c, MAC))
        };
        let setup_status = self.current_setup_status(cx);
        let first = (self.bootstrap.read(cx).last())
            .filter(|b| b.projects.is_empty())
            .map(|b| {
                let setup_steps = model::setup_steps(setup_status);
                let finish_setup = match setup_status {
                    Some(_) => !setup_steps.is_empty(),
                    None => model::setup(Some(&b.config)),
                };
                FirstRun {
                    version: concat!("Hyprlayer ", env!("CARGO_PKG_VERSION")).into(),
                    open_chord: chord("project.open"),
                    settings_chord: chord("nav.settings"),
                    finish_setup,
                    setup_steps,
                }
            });
        if self.waiting(first.is_some(), nav.read(cx), cx) {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(t.surface)
                .when(self.spinner_due, |el| {
                    el.child(hyprlayer_ui::icon::spinner(Size::Sm, t.ink_dim))
                })
                .into_any_element();
        }
        if let Some(first) = first {
            let el = self.first_run(&first, t, cx);
            (self.shown, self.first_run) = (None, Some(first));
            return el;
        }
        self.first_run = None;
        self.open = picks(nav.read(cx), cx);
        let home = {
            let n = nav.read(cx);
            let boot = self.bootstrap.read(cx).last();
            model::build(&Inputs {
                now: self.now,
                config: boot.map(|b| &b.config),
                setup_status,
                projects: boot.map_or(&[][..], |b| b.projects.as_slice()),
                workstreams: {
                    let q = n.workstreams.read(cx);
                    q.last().map(Vec::as_slice).or(q.error().map(|_| &[][..]))
                },
                archived: n.archived.read(cx).last().map_or(&[][..], Vec::as_slice),
                docs: {
                    let q = self.docs.read(cx);
                    q.last().or(q.error().map(|_| &NO_DOCS))
                },
                graph: &self.graph,
                open: &self.open,
                ptys: self.ptys.read(cx).last().map_or(&[][..], Vec::as_slice),
                registry: n.sessions.read(cx).last().map_or(&[][..], Vec::as_slice),
            })
        };
        let el = self.page(&home, chord("search.open"), zoom, window, t, cx);
        self.shown = Some(home);
        el
    }
}

impl Dashboard {
    fn page(
        &self,
        home: &Home,
        chord: Option<String>,
        zoom: f32,
        window: &Window,
        t: Tokens,
        cx: &App,
    ) -> AnyElement {
        let gutter = zpx(if self.wide { 44.0 } else { 28.0 });
        let search = hero_search(&self.nav, home.documents, chord, zoom, t);
        // Centred on the page during setup, else above the pills.
        let (centred, inline) = if home.setup {
            (Some(search), None)
        } else {
            (None, Some(search))
        };
        let content = div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .px(gutter)
            .pt(zpx(28.0))
            .pb(zpx(24.0))
            .child(self.header(home, t, cx))
            .child(self.band(spacer(16.0, 1.0), Band::Upper, &home.pins, t))
            .when_some(home.pills.as_ref(), |el, pills| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(zpx(14.0))
                        .children(inline)
                        .child(stat_pills(pills, &self.nav, t))
                        .when(home.no_docs, |el| {
                            el.child(tracked(
                                "dashboard:no-docs",
                                div()
                                    .relative()
                                    .max_w(zpx(420.0))
                                    .text_center()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim)
                                    .child(
                                        "No documents yet. Agents file research, plans, and notes \
                                         here as they work, and they light up as a connected graph.",
                                    ),
                            ))
                        }),
                )
            })
            .child(self.band(spacer(24.0, 1.5), Band::Lower, &home.pins, t))
            .when_some(home.panels.as_ref(), |el, panels| {
                el.child(self.panels(panels, t, zoom, window, cx))
            });
        let page = div()
            .id("dashboard")
            .relative()
            .size_full()
            .min_h(zpx(560.0))
            .overflow_hidden()
            .bg(t.surface)
            .child(self.knowledge.clone())
            .when(home.scrim, |el| {
                el.child(tracked("dashboard:scrim", scrim(t)))
            })
            .when_some(centred, |el, search| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(relative(0.5))
                        .h(zpx(0.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .px(gutter)
                        .child(search),
                )
            })
            .child(content)
            .when(
                home.panels.is_none() && (home.setup || !home.setup_steps.is_empty()),
                |el| el.child(self.setup_pill(&home.setup_steps, true, t)),
            );
        tracked("dashboard", page).into_any_element()
    }

    fn header(&self, home: &Home, t: Tokens, cx: &App) -> Div {
        let status = &home.status;
        let show_inline_setup =
            home.panels.is_some() && (home.setup || !home.setup_steps.is_empty());
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(10.0))
            .block_mouse_except_scroll()
            .when(show_inline_setup, |el| {
                el.child(self.setup_pill(&home.setup_steps, false, t))
            })
            .child(tracked(
                "dashboard:discover",
                on_click(
                    button("dashboard:discover", false, Ground::Surface, t, cx),
                    &self.nav,
                    Arc::new(discover::open),
                )
                .child("Discover"),
            ))
            .child(tracked(
                "dashboard:add-repo",
                on_click(
                    button("dashboard:add-repo", true, Ground::Surface, t, cx).gap(zpx(6.0)),
                    &self.nav,
                    Arc::new(|n, window, cx| add_project(n, Mode::Clone, None, window, cx)),
                )
                .child(icon(Key::Add, Size::Xs))
                .child("Add repo"),
            ));
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .justify_between()
            .gap(zpx(16.0))
            .child(
                div()
                    .flex_1()
                    .min_w(Type::H1.size() * 13.0)
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(tracked("dashboard:date", label(&home.date, t).relative()))
                    .child(tracked(
                        "dashboard:greeting",
                        title(Type::H1, home.greeting.clone(), cx)
                            .relative()
                            .mt(zpx(6.0))
                            .max_w_full()
                            .truncate()
                            .text_color(t.ink),
                    ))
                    .child(tracked(
                        "dashboard:status",
                        div()
                            .relative()
                            .mt(zpx(10.0))
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child(dot(
                                "dashboard:status-dot",
                                7.0,
                                color(status.tone, &t),
                                status.pulse && !self.still,
                            ))
                            .child(status.text.clone()),
                    )),
            )
            .child(actions)
    }

    fn band(&self, spacer: Div, band: Band, pins: &[Pin], t: Tokens) -> Div {
        let pins = pins
            .iter()
            .zip(PIN_SLOTS)
            .filter(|(_, (b, ..))| self.wide && *b == band)
            .map(|(pin, (_, left, top))| self.pin(pin, left, top, t));
        spacer.relative().children(pins)
    }

    fn pin(&self, pin: &Pin, left: f32, top: f32, t: Tokens) -> Div {
        let key = format!("dashboard:pin:{}", pin.id);
        let border = pin
            .border
            .map_or(t.edge, |tone| color(tone, &t).opacity(0.3));
        let open = open_workstream(pin.id.clone(), pin.session_id.clone());
        let button = div()
            .id(SharedString::from(key.clone()))
            .block_mouse_except_scroll()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(t.panel.opacity(0.7))
            .px(zpx(10.0))
            .py(zpx(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.text_color(t.ink))
            .child(dot(
                format!("{key}:dot"),
                6.0,
                color(pin.tone, &t),
                pin.pulse && !self.still,
            ))
            .child(div().max_w(zpx(240.0)).truncate().child(pin.label.clone()));
        // `-translate-y-1/2`: a zero-height row centres the pin on its slot's line.
        div()
            .absolute()
            .left(relative(left))
            .top(relative(top))
            .h(zpx(0.0))
            .flex()
            .items_center()
            .child(tracked(key, on_click(button, &self.nav, open)))
    }

    fn panels(&self, panels: &Panels, t: Tokens, zoom: f32, window: &Window, cx: &App) -> Div {
        let live = !panels.live.is_empty();
        // `lg:grid-cols-[3fr_2fr]` while agents are live, else `[2fr_3fr]`.
        let (left, right) = if live { (3.0, 2.0) } else { (2.0, 3.0) };
        // An unpadded track: a padded flex item's basis can't drop below its padding, so `fr`
        // shares would skew by the panels' 34px.
        let cell = |el: Div, grow: f32| {
            if self.wide {
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_grow(grow)
                    .flex_basis(relative(0.0))
                    .child(el.flex_1())
            } else {
                el
            }
        };
        div()
            .flex()
            .when(!self.wide, |el| el.flex_col())
            .gap(zpx(16.0))
            .block_mouse_except_scroll()
            .child(cell(self.live_now(panels, t, zoom, window, cx), left))
            .child(cell(self.activity(&panels.recent, t, zoom), right))
    }

    fn live_now(&self, panels: &Panels, t: Tokens, zoom: f32, window: &Window, cx: &App) -> Div {
        let head = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(label("Live now", t))
            .when(!panels.live.is_empty(), |el| {
                el.child(
                    div()
                        .rounded_full()
                        .border_1()
                        .border_color(t.accent.opacity(0.25))
                        .bg(t.accent.opacity(0.1))
                        .px(zpx(8.0))
                        .py(zpx(1.0))
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.accent)
                        .child(live_panel_badge(panels.live.len())),
                )
            });
        let body = if panels.live.is_empty() {
            self.live_empty(panels, t, cx)
        } else {
            let rem = window.rem_size();
            let gap = zpx(8.0).to_pixels(rem).round();
            let budget = self.live_budget(window, rem);
            let max_h = live_list_height(&panels.live, budget, gap, rem);
            div()
                .id("dashboard:live")
                .mt(zpx(12.0))
                .flex()
                .flex_col()
                .gap(gap)
                .max_h(max_h)
                .overflow_y_scroll()
                .children(panels.live.iter().map(|c| self.agent_card(c, t, rem)))
                .into_any_element()
        };
        tracked(
            "dashboard:live-panel",
            glass(t, zoom).child(head).child(body),
        )
    }

    fn live_budget(&self, window: &Window, rem: Pixels) -> Pixels {
        let home_h = (window.viewport_size().height - px(74.0)).max(zpx(560.0).to_pixels(rem));
        let stacked = if self.wide {
            px(0.0)
        } else {
            zpx(208.0).to_pixels(rem)
        };
        let chrome = zpx(52.0 + 240.0 + 64.0).to_pixels(rem) + stacked;
        (home_h - chrome).min(zpx(LIVE_MAX_H).to_pixels(rem))
    }

    fn live_empty(&self, panels: &Panels, t: Tokens, cx: &App) -> AnyElement {
        let mut text = panels.empty_hint.clone();
        let mut at = 0..0;
        if let Some(s) = &panels.shipped {
            text.push_str(" Your last agent shipped ");
            at = text.len()..text.len() + s.title.len();
            text.push_str(&s.title);
            text.push_str(&format!(" (PR #{}) {}.", s.pr, s.ago));
        }
        let start = panels.start.clone().map(|project| {
            let go: Go = Arc::new(move |n, window, cx| {
                n.go(Route::project(&project), cx);
                n.new_workstream(window, cx);
            });
            tracked(
                "dashboard:start-agent",
                on_click(
                    button("dashboard:start-agent", false, Ground::Panel, t, cx),
                    &self.nav,
                    go,
                )
                .child("Start an agent"),
            )
        });
        div()
            .flex()
            .flex_1()
            .flex_col()
            .justify_center()
            .gap(zpx(12.0))
            .py(zpx(8.0))
            .child(
                div()
                    .typed(Type::Body)
                    .line_height(prose_line_height())
                    .text_color(t.ink_dim)
                    .child(bold(text, at, t.ink)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(zpx(10.0))
                    .children(start)
                    .child(tracked(
                        "dashboard:open-library",
                        on_click(
                            button("dashboard:open-library", false, Ground::Panel, t, cx),
                            &self.nav,
                            Arc::new(|n, _, cx| n.open_library_unscoped(cx)),
                        )
                        .child("Open library"),
                    )),
            )
            .into_any_element()
    }

    fn agent_card(&self, card: &Card, t: Tokens, rem: Pixels) -> AnyElement {
        let key = format!("dashboard:live:{}", card.id);
        let stage = stage_color(card.stage, &t);
        let detail = match &card.detail {
            Detail::Diff {
                additions,
                deletions,
                files,
            } => {
                let add = format!("+{additions}");
                let del = format!("−{deletions}");
                let noun = if *files == 1 { "file" } else { "files" };
                let text = format!("{add} {del} · {files} {noun}");
                let tint = |c: Hsla| HighlightStyle {
                    color: Some(c),
                    ..Default::default()
                };
                let del_at = add.len() + 1;
                StyledText::new(text).with_highlights([
                    (0..add.len(), tint(t.diff_add)),
                    (del_at..del_at + del.len(), tint(t.diff_del)),
                ])
            }
            Detail::Text(text) => StyledText::new(note::collapsed(text)),
        };
        let badge = card.badge.as_ref().map(|badge| {
            let (bg, ink, text) = match badge {
                Badge::Stage(Stage::General) => {
                    (t.edge.opacity(0.6), t.ink_dim, "general".to_string())
                }
                Badge::Stage(s) => (stage.opacity(0.1), stage, s.as_str().to_string()),
                Badge::State(a) => {
                    let c = match a {
                        Activity::NeedsYou => t.attention,
                        Activity::Error => t.bad,
                        _ => t.ok,
                    };
                    (c.opacity(0.15), c, a.as_str().replacen('-', " ", 1))
                }
            };
            div()
                .flex_none()
                .rounded_full()
                .px(zpx(8.0))
                .py(zpx(1.0))
                .bg(bg)
                .text_color(ink)
                .typed(Type::UiSm)
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        });
        let row = div()
            .flex()
            .w_full()
            .items_center()
            .gap(zpx(10.0))
            .child(dot(
                format!("{key}:dot"),
                8.0,
                color(card.tone, &t),
                card.pulse && !self.still,
            ))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.45))
                    .truncate()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(card.title.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(detail),
            )
            .children(badge)
            .when_some(card.elapsed.clone(), |el, elapsed| {
                el.child(
                    div()
                        .flex_none()
                        .min_w(zpx(36.0))
                        .whitespace_nowrap()
                        .text_right()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(elapsed),
                )
            });
        let meter = card.meter.map(|pct| {
            div()
                .relative()
                .h(zpx(3.0))
                .w_full()
                .overflow_hidden()
                .rounded_full()
                .bg(t.panel_2.opacity(0.8))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(relative(pct as f32 / 100.0))
                        .rounded_full()
                        .bg(stage),
                )
        });
        let el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .flex()
            .flex_none()
            .flex_col()
            .h(live_card_height(card, rem))
            .w_full()
            .gap(zpx(8.0))
            .rounded(zpx(10.0))
            .border_1()
            .border_color(t.edge.opacity(0.7))
            .bg(t.panel_2.opacity(0.4))
            .px(zpx(12.0))
            .py(zpx(10.0))
            .cursor_pointer()
            .hover(move |s| s.border_color(t.ink_dim.opacity(0.4)))
            .child(row)
            .children(meter);
        let open = open_workstream(card.id.clone(), card.session_id.clone());
        tracked(key, on_click(el, &self.nav, open)).into_any_element()
    }

    fn activity(&self, rows: &[Row], t: Tokens, zoom: f32) -> Div {
        let archive: Go = Arc::new(|n, window, cx| n.open_archive(window, cx));
        let head = div()
            .flex()
            .items_baseline()
            .child(label("Latest activity", t))
            .child(div().flex_1())
            .child(tracked(
                "dashboard:view-all",
                on_click(
                    div()
                        .id("dashboard:view-all")
                        .relative()
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink)),
                    &self.nav,
                    archive.clone(),
                )
                .child("View all →"),
            ));
        let list = div()
            .id("dashboard:recent")
            .mt(zpx(8.0))
            .flex()
            .flex_col()
            .gap(zpx(2.0))
            .max_h(zpx(170.0))
            .overflow_y_scroll()
            .when(rows.is_empty(), |el| {
                el.child(
                    div()
                        .px(zpx(6.0))
                        .py(zpx(8.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("No activity yet."),
                )
            })
            .children(rows.iter().map(|row| {
                let key = format!("dashboard:recent:{}", row.id);
                let go = match row.archived {
                    Some(_) => archive.clone(),
                    None => open_workstream(row.id.clone(), None),
                };
                let el = div()
                    .id(SharedString::from(key.clone()))
                    .relative()
                    .flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(zpx(10.0))
                    .rounded(zpx(8.0))
                    .px(zpx(6.0))
                    .py(zpx(4.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.5)))
                    .child(dot(format!("{key}:dot"), 6.0, color(row.tone, &t), false))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(row.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(row.project.clone()),
                    )
                    .child(div().min_w_0().flex_1())
                    .when_some(row.archived, |el, merged| {
                        el.child(
                            div()
                                .flex_none()
                                .typed(Type::Meta)
                                .text_color(if merged { t.ok } else { t.ink_dim })
                                .child(if merged { "merged" } else { "archived" }),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .min_w(zpx(32.0))
                            .whitespace_nowrap()
                            .text_right()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(row.age.clone()),
                    );
                tracked(key, on_click(el, &self.nav, go))
            }));
        tracked(
            "dashboard:activity-panel",
            glass(t, zoom).child(head).child(list),
        )
    }

    fn setup_pill(&self, steps: &[String], floating: bool, t: Tokens) -> AnyElement {
        let label = model::finish_setup_label(steps);
        let el = div()
            .id("dashboard:setup")
            .block_mouse_except_scroll()
            .when(floating, |el| {
                el.absolute().bottom(zpx(24.0)).right(zpx(24.0))
            })
            .when(!floating, |el| el.relative())
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .rounded_full()
            .border_1()
            .border_color(t.edge)
            .bg(t.panel.opacity(0.75))
            .px(zpx(14.0))
            .py(if floating { zpx(8.0) } else { zpx(6.0) })
            .cursor_pointer()
            .hover(move |s| s.border_color(t.ink_dim.opacity(0.4)))
            .child(dot("dashboard:setup:dot", 6.0, t.accent, false))
            .child(
                div()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronRight, Size::Sm)),
            );
        tracked(
            "dashboard:setup",
            on_click(el, &self.nav, Arc::new(|n, _, cx| open_onboarding(n, cx))),
        )
        .into_any_element()
    }
}

fn live_card_height(card: &Card, rem: Pixels) -> Pixels {
    let border = px(2.0);
    let pad = zpx(20.0).to_pixels(rem);
    let body = Type::Body
        .line_height()
        .to_pixels(AbsoluteLength::Pixels(px(0.0)), rem);
    let badge = zpx(2.0).to_pixels(rem)
        + Type::UiSm
            .line_height()
            .to_pixels(AbsoluteLength::Pixels(px(0.0)), rem);
    let meter = if card.meter.is_some() {
        zpx(11.0).to_pixels(rem)
    } else {
        px(0.0)
    };
    (border + pad + body.max(badge) + meter).ceil()
}

fn live_list_height(cards: &[Card], budget: Pixels, gap: Pixels, rem: Pixels) -> Pixels {
    let Some((first, rest)) = cards.split_first() else {
        return px(0.0);
    };
    let mut height = live_card_height(first, rem);
    for card in rest {
        let next = height + gap + live_card_height(card, rem);
        if next > budget {
            break;
        }
        height = next;
    }
    height
}

/// `min-h-N flex-[grow]`.
fn spacer(min: f32, grow: f32) -> Div {
    div()
        .min_h(zpx(min))
        .flex_grow(grow)
        .flex_basis(relative(0.0))
}

/// `GLASS_PANEL`, less the backdrop blur GPUI has no per-element form of.
fn glass(t: Tokens, zoom: f32) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_h(zpx(150.0))
        .min_w_0()
        .rounded(zpx(14.0))
        .border_1()
        .border_color(t.edge)
        .bg(frosted(t, 0.75))
        .p(zpx(16.0))
        .shadow(elevation::float(16.0, 48.0, zoom, &t))
}

/// `PANEL_SCRIM`: one band per pair of stops, as GPUI's gradient takes two.
fn scrim(t: Tokens) -> Div {
    let bands = SCRIM.windows(2).map(|pair| {
        let [(from, a), (to, b)] = [pair[0], pair[1]];
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(relative(from))
            .h(relative(to - from))
            .bg(linear_gradient(
                180.0,
                linear_color_stop(t.surface.opacity(a), 0.0),
                linear_color_stop(t.surface.opacity(b), 1.0),
            ))
    });
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(zpx(300.0))
        .children(bands)
}

fn live_panel_badge(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 {
            "workstream"
        } else {
            "workstreams"
        }
    )
}

fn running_pill_text(count: usize) -> String {
    format!(
        "{count} {} running",
        if count == 1 { "agent" } else { "agents" }
    )
}

fn stat_pills(p: &Pills, nav: &WeakEntity<Navigation>, t: Tokens) -> Stateful<Div> {
    let pill = |n: usize, word: &str| {
        let count = n.to_string();
        let text = format!("{count} {word}");
        div()
            .rounded_full()
            .border_1()
            .border_color(t.edge)
            .bg(t.panel.opacity(0.6))
            .px(zpx(12.0))
            .py(zpx(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(bold(text, 0..count.len(), t.ink))
    };
    let plural = |n: usize, one: &str, many: &str| if n == 1 { one } else { many }.to_string();
    let docs = p.documents as usize;
    let tail = if p.agents_live > 0 {
        let count = p.agents_live.to_string();
        let text = running_pill_text(p.agents_live);
        Some(
            div()
                .rounded_full()
                .border_1()
                .border_color(t.accent.opacity(0.3))
                .bg(t.accent.opacity(0.1))
                .px(zpx(12.0))
                .py(zpx(4.0))
                .typed(Type::UiSm)
                .text_color(t.accent)
                .child(bold(text, 0..count.len(), t.accent)),
        )
    } else {
        (p.week > 0).then(|| {
            pill(
                p.week,
                &format!("workstream{} this week", if p.week == 1 { "" } else { "s" }),
            )
        })
    };
    let el = div()
        .id("dashboard:pills")
        .relative()
        .block_mouse_except_scroll()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .child(tracked(
            "dashboard:pill:documents",
            on_click(
                pill(docs, &plural(docs, "document", "documents"))
                    .id("dashboard:pill:documents")
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.ink_4)),
                nav,
                Arc::new(|n, _, cx| n.open_library_unscoped(cx)),
            ),
        ))
        .child(pill(p.links, &plural(p.links, "link", "links")))
        .child(pill(p.projects, &plural(p.projects, "project", "projects")))
        .children(tail);
    let el = match p.hint.clone() {
        Some(hint) => el.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
        None => el,
    };
    tracked("dashboard:pills", el)
}

/// `Kbd`'s chip around a formatted chord.
fn kbd(chord: String, t: Tokens) -> Div {
    hyprlayer_ui::kbd::chord(&chord, &t)
}

/// `HeroSearch`: opens the search palette, showing `search.open`'s effective chord.
fn hero_search(
    nav: &WeakEntity<Navigation>,
    total: u32,
    chord: Option<String>,
    zoom: f32,
    t: Tokens,
) -> AnyElement {
    let what = match total {
        0 => String::new(),
        1 => "1 document, ".into(),
        n => format!("{n} documents, "),
    };
    let kbd = chord.map(|chord| kbd(chord, t));
    let open: Go = Arc::new(|_, window, cx| {
        if let Some(cmd) = keymap::command("search.open") {
            window.dispatch_action((cmd.action)(), cx);
        }
    });
    let el = div()
        .id("dashboard:hero-search")
        .relative()
        .block_mouse_except_scroll()
        .flex()
        .w_full()
        .max_w(zpx(560.0))
        .items_center()
        .gap(zpx(12.0))
        .rounded(zpx(13.0))
        .border_1()
        .border_color(t.edge)
        .bg(frosted(t, 0.7))
        .px(zpx(18.0))
        .py(zpx(14.0))
        .shadow(elevation::float(12.0, 40.0, zoom, &t))
        .cursor_pointer()
        .hover(move |s| s.border_color(t.ink_dim.opacity(0.5)))
        .child(
            div()
                .flex()
                .text_color(t.ink_dim)
                .child(icon(Key::Search, Size::Md)),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(format!("Search {what}workstreams, agents…")),
        )
        .children(kbd);
    tracked("dashboard:hero-search", on_click(el, nav, open)).into_any_element()
}
