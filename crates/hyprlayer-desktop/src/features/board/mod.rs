//! The project page's board (`ProjectPipeline`): the pipeline columns, triage and table views.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, AnyElement, AnyView, App, AppContext as _, Bounds, Context, Entity, EntityId,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription,
    WeakEntity, Window,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_client::error::AppError;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_core::CoreError;
use hyprlayer_models::{GoalSource, LeadView, SessionState, Stage, WorkstreamStatus, WorktreeMode};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use hyprlayer_ui::button::{button, with_icon, Variant};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{bordered, segment};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{menu_item, sized_menu, tracked, tracked_with, Anchors};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::{self, UiError};
use crate::features::dashboard::fleet;
use crate::features::dashboard::model::compact_age;
use crate::features::goals::{GoalRequest, StartRequest, Target};
use crate::features::projects::{git_chip, pr_items};
use crate::features::review::Review;
use crate::features::session::live;
use crate::features::session::model::SessionModel;
use crate::format::now_ms;
use crate::navigation::Navigation;
use crate::query::Query;
use crate::services::Services;
use crate::state::BoardView as BoardMode;
use crate::tabs::tree::SESSION;

mod blank;
mod card;
mod picker;

pub use card::Cards;
use card::{board_columns, merged_card, waited_chip, Placed};

pub use crate::navigation::{column_of, BoardColumn as Column};

impl Column {
    pub const ALL: [Column; 5] = [
        Self::Planning,
        Self::Implementing,
        Self::Waiting,
        Self::Review,
        Self::Merged,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Planning => "Planning",
            Self::Implementing => "Implementing",
            Self::Waiting => "Waiting",
            Self::Review => "Review",
            Self::Merged => "Merged",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::Implementing => "implementing",
            Self::Waiting => "waiting",
            Self::Review => "review",
            Self::Merged => "merged",
        }
    }

    fn dot(self, t: Tokens) -> Hsla {
        match self {
            Self::Planning => t.ink_4,
            Self::Implementing => t.accent,
            Self::Waiting => t.warn,
            Self::Review => t.info,
            Self::Merged => t.ok,
        }
    }

    /// `PIPELINE_COLUMNS`' `count`: Waiting's reads in `warn-ink`.
    fn count(self, t: Tokens) -> Hsla {
        match self {
            Self::Waiting => t.warn_ink,
            other => other.dot(t),
        }
    }

    /// The header's dot; a busy Implementing wears `ring-[3px] ring-accent/15`.
    fn header_dot(self, count: usize, t: Tokens) -> AnyElement {
        let dot = div().size(zpx(8.0)).rounded_full().bg(self.dot(t));
        match self == Self::Implementing && count > 0 {
            // The ring is a shadow in Tauri, so it takes no room.
            true => div()
                .flex_none()
                .m(zpx(-3.0))
                .size(zpx(14.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(t.accent.opacity(0.15))
                .child(dot)
                .into_any_element(),
            false => dot.flex_none().into_any_element(),
        }
    }
}

/// `PipelineLive`: a card's most urgent agent.
#[derive(Clone)]
pub(super) struct Live {
    pub(super) activity: fleet::Activity,
    pub(super) session: Option<String>,
    pub(super) line: Option<String>,
}

/// Per-frame snapshot of a project's board: workstreams, folded live status, and lead ask,
/// each computed once per render instead of per card.
pub(super) struct BoardFrame {
    pub(super) all: Vec<WorkstreamView>,
    pub(super) shown: Vec<WorkstreamView>,
    pub(super) live: HashMap<String, Live>,
    pub(super) ask: Option<card::Ask>,
    pub(super) folder: bool,
    pub(super) driving: HashSet<String>,
}

impl BoardFrame {
    pub(super) fn live_of(&self, id: &str) -> Option<&Live> {
        self.live.get(id)
    }

    pub(super) fn needs_you(&self, id: &str) -> bool {
        self.live_of(id)
            .is_some_and(|live| live.activity == fleet::Activity::NeedsYou)
    }

    pub(super) fn column(&self, w: &WorkstreamView) -> Column {
        let asked = self
            .ask
            .as_ref()
            .is_some_and(|ask| ask.subject == w.item.id);
        column_of(w, asked || self.needs_you(&w.item.id))
    }

    pub(super) fn columns(&self) -> BTreeMap<Column, Vec<Placed>> {
        board_columns(
            &self.shown,
            |w| self.column(w),
            |w| {
                self.ask
                    .as_ref()
                    .is_some_and(|ask| ask.subject == w.item.id)
            },
        )
    }

    fn branches_line(&self) -> Option<String> {
        let branches = self
            .all
            .iter()
            .filter(|w| w.item.worktree_mode != WorktreeMode::Folder)
            .count();
        let noun = if branches == 1 { "branch" } else { "branches" };
        (!self.folder).then(|| format!("{branches} {noun} active"))
    }
}

/// `LeadCard`'s facts.
struct LeadWait {
    workstream: String,
    question: Option<String>,
    line: Option<String>,
    since: Option<f64>,
}

impl LeadWait {
    fn line(&self) -> Option<&str> {
        self.question.as_deref().or(self.line.as_deref())
    }

    fn answer(&self) -> &'static str {
        match self.question {
            Some(_) => "answer below ↓",
            None => "Answer",
        }
    }
}

const MERGED_VISIBLE: usize = 2;

/// `triageKeyOf` over the workstream's live sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Triage {
    NeedsYou,
    Failed,
    Finished,
    Running,
    Idle,
}

impl Triage {
    const ALL: [Triage; 5] = [
        Self::NeedsYou,
        Self::Failed,
        Self::Finished,
        Self::Running,
        Self::Idle,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Failed => "Failed",
            Self::Finished => "Finished a turn",
            Self::Running => "Running",
            Self::Idle => "Idle",
        }
    }

    /// `triageKeyOf`.
    fn of(activity: Option<fleet::Activity>) -> Self {
        use fleet::Activity as A;
        match activity {
            Some(A::NeedsYou) => Self::NeedsYou,
            Some(A::Error) => Self::Failed,
            Some(A::Review) => Self::Finished,
            Some(A::Working | A::Background) => Self::Running,
            None => Self::Idle,
        }
    }
}

fn merged_today(archived: &[ArchivedWorkstreamView], project: &str) -> Vec<ArchivedWorkstreamView> {
    use chrono::{Local, TimeZone as _};
    let midnight = Local::now().date_naive().and_hms_opt(0, 0, 0);
    let start = midnight
        .and_then(|m| Local.from_local_datetime(&m).earliest())
        .map_or(0.0, |m| m.timestamp_millis() as f64);
    let mut out: Vec<ArchivedWorkstreamView> = archived
        .iter()
        .filter(|a| a.item.project_path == project)
        .filter(|a| matches!(a.info.pr, ArchivedPr::Merged { .. }))
        .filter(|a| a.item.archived_at.unwrap_or_default() >= start)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.item
            .archived_at
            .unwrap_or_default()
            .total_cmp(&a.item.archived_at.unwrap_or_default())
    });
    out
}

/// Shell state synced into `BoardView` without reading `Navigation` in `new()`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct BoardProps {
    pub project: Option<String>,
    pub view: BoardMode,
    pub archiving: BTreeSet<String>,
    pub tab_activity_rev: u64,
    pub tabs_rev: u64,
}

/// Dedicated GPUI view entity for the project board (header, columns/triage/table, blank state,
/// card PR/plan queries, and project picker). Mounted cached beside `LeadDockView` so sidebar,
/// Lead dock (`HostPoll`), and statusbar updates skip re-rendering the board.
pub struct BoardView {
    pub(super) nav: WeakEntity<Navigation>,
    pub(super) services: Services,
    pub(super) archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
    pub(super) leads: Entity<Query<(), Vec<LeadView>>>,
    pub(crate) cards: Cards,
    pub(super) project_picker: Option<Bounds<Pixels>>,
    pub(super) props: BoardProps,
    active: bool,
    sync_signal: Entity<()>,
    renders: u64,
    model_observers: HashMap<EntityId, Subscription>,
    #[cfg(test)]
    pub(super) last_lines: std::cell::RefCell<HashMap<String, Option<String>>>,
    #[cfg(test)]
    pub(crate) sync_runs: usize,
    _subscriptions: Vec<Subscription>,
}

impl BoardView {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sync_signal = cx.new(|_| ());
        let subscriptions = vec![
            cx.observe(&sync_signal, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
            cx.observe(&services.bootstrap, |_, _, cx| cx.notify()),
            cx.observe(&services.workstreams, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
            cx.observe(&services.sessions, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
            cx.observe(&services.ptys, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&archived, |_, _, cx| cx.notify()),
            cx.observe(&leads, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
        ];
        Self {
            nav,
            services,
            archived,
            leads,
            cards: Cards::default(),
            project_picker: None,
            props: BoardProps::default(),
            active: false,
            sync_signal,
            renders: 0,
            model_observers: HashMap::new(),
            #[cfg(test)]
            last_lines: std::cell::RefCell::new(HashMap::new()),
            #[cfg(test)]
            sync_runs: 0,
            _subscriptions: subscriptions,
        }
    }

    fn sync_subscriptions(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        #[cfg(test)]
        {
            self.sync_runs += 1;
        }
        let Some(project) = self.props.project.clone() else {
            self.cards
                .retain_workstreams(&HashSet::new(), &HashSet::new());
            self.model_observers.clear();
            return;
        };
        let (frame, open_models) = {
            let nav_entity = self.nav.upgrade();
            let nav = nav_entity.as_ref().map(|n| n.read(cx));
            let frame = self.board_frame(&project, nav, cx);
            let mut models = nav
                .map(|n| crate::features::dashboard::open_models(n, cx))
                .unwrap_or_default();
            if let Some(lead_model) = self
                .lead_for(&project, cx)
                .and_then(|l| l.session_id)
                .and_then(|id| live::get(&id, cx))
            {
                models.push(lead_model);
            }
            (frame, models)
        };
        self.sync_model_observers(&open_models, cx);
        if frame.all.is_empty() {
            self.cards
                .retain_workstreams(&HashSet::new(), &HashSet::new());
        } else {
            self.want_card_reads(&project, &frame, cx);
        }
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    #[cfg(test)]
    pub(crate) fn last_rendered_line(&self, id: &str) -> Option<String> {
        self.last_lines.borrow().get(id).cloned().flatten()
    }

    pub(crate) fn picker_open(&self) -> bool {
        self.project_picker.is_some()
    }

    pub(crate) fn clear_model_observers(&mut self) {
        self.model_observers.clear();
    }

    fn sync_model_observers(&mut self, models: &[Entity<SessionModel>], cx: &mut Context<Self>) {
        let live_ids: HashSet<EntityId> = models.iter().map(Entity::entity_id).collect();
        self.model_observers.retain(|id, _| live_ids.contains(id));
        for model in models {
            let id = model.entity_id();
            self.model_observers.entry(id).or_insert_with(|| {
                let mut last_structural = model.read(cx).structural_rev();
                let mut last_stream = model.read(cx).stream_rev();
                cx.observe(model, move |this, model, cx| {
                    let m = model.read(cx);
                    let (s_rev, t_rev) = (m.structural_rev(), m.stream_rev());
                    // Pure PartialText tail appends never change working_line, tokens, since, or queued.
                    let text_only = s_rev == last_structural && t_rev != last_stream;
                    last_structural = s_rev;
                    last_stream = t_rev;
                    if !text_only {
                        this.sync_subscriptions(cx);
                        cx.notify();
                    }
                })
            });
        }
    }

    pub(crate) fn sync(&mut self, props: BoardProps, cx: &mut Context<Self>) {
        let activating = !self.active;
        self.active = true;
        if self.props != props || activating {
            if self.props.project != props.project {
                self.project_picker = None;
                self.cards.set_project(props.project.as_deref());
                if props.project.is_none() {
                    self.model_observers.clear();
                }
            }
            self.props = props;
            self.sync_signal.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// Leaves the board view while preserving card PR/plan caches and open folds when staying
    /// within the same project (e.g., opening one of its workstreams).
    pub(crate) fn leave_board(&mut self, project: Option<&str>) {
        self.active = false;
        self.props.project = project.map(str::to_string);
        self.cards.set_project(project);
        self.clear_model_observers();
    }

    pub(crate) fn retain_workstreams(
        &mut self,
        live: &HashSet<String>,
        live_plans: &HashSet<String>,
    ) {
        self.cards.retain_workstreams(live, live_plans);
    }

    pub(super) fn project(&self, path: &str, cx: &App) -> Option<ProjectView> {
        self.services
            .projects(cx)?
            .iter()
            .find(|p| p.path == path)
            .cloned()
    }

    fn lead_for(&self, project: &str, cx: &App) -> Option<LeadView> {
        crate::features::lead::lead_for(&self.leads, project, cx)
    }

    pub(super) fn carried_plan(&self, id: &str, cx: &App) -> Option<String> {
        self.nav
            .upgrade()
            .and_then(|nav| nav.read(cx).carried_plan(id))
    }

    fn project_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        self.services.project_workstreams(project, cx)
    }

    fn board_frame(&self, project: &str, nav: Option<&Navigation>, cx: &App) -> BoardFrame {
        let all = self.project_workstreams(project, cx);
        let lead = self.lead_for(project, cx);
        let main = lead
            .as_ref()
            .and_then(|l| l.session_id.as_ref().and(l.workstream_id.as_ref()));
        let shown: Vec<WorkstreamView> = all
            .iter()
            .filter(|w| Some(&w.item.id) != main)
            .cloned()
            .collect();
        let open = nav
            .map(|n| crate::features::dashboard::picks(n, cx))
            .unwrap_or_default();
        let ptys = self
            .services
            .ptys
            .read(cx)
            .last()
            .map_or(&[][..], Vec::as_slice);
        let registry = self
            .services
            .sessions
            .read(cx)
            .last()
            .map_or(&[][..], Vec::as_slice);
        let folded = fleet::fold(&shown, &open, ptys, registry);
        let live: HashMap<String, Live> = folded
            .live
            .into_iter()
            .map(|item| {
                (
                    item.view.item.id.clone(),
                    Live {
                        activity: item.activity,
                        session: item.session_id,
                        line: item.line,
                    },
                )
            })
            .collect();
        let ask = self.lead_ask_in(lead.as_ref(), &shown, cx);
        let driving = lead
            .map(|l| l.driving.into_iter().collect())
            .unwrap_or_default();
        let folder = self.folder_project(project, cx);
        BoardFrame {
            all,
            shown,
            live,
            ask,
            folder,
            driving,
        }
    }

    /// `leadCard`: the Lead waits on you, about nothing the board shows.
    fn lead_wait(&self, project: &str, frame: &BoardFrame, cx: &App) -> Option<LeadWait> {
        let lead = self.lead_for(project, cx)?;
        let (workstream, session) = (lead.workstream_id?, lead.session_id?);
        let listed = frame.all.iter().any(|w| w.item.id == workstream);
        let waiting = (self.services.sessions.read(cx).last()?.iter()).any(|a| {
            a.session.id == session
                && matches!(
                    a.session.state,
                    SessionState::AwaitingPermission | SessionState::AwaitingQuestion
                )
        });
        let model = live::get(&session, cx);
        let entry = model.as_ref().and_then(|m| m.read(cx).entry());
        let pending = entry.and_then(|e| e.view.pending_question.as_ref());
        let subject = frame.ask.is_some();
        (listed && waiting && !subject).then(|| LeadWait {
            workstream,
            question: pending
                .and_then(|q| q.questions.first())
                .map(|q| q.question.clone()),
            line: entry.map(|e| fleet::pending_line(e, fleet::naming(e))),
            since: entry.and_then(|e| e.awaiting_since),
        })
    }

    /// `LeadCard`, atop Waiting.
    fn render_lead_card(&self, wait: &LeadWait, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = wait.workstream.clone();
        let waited = wait.since.map_or_else(
            || "Waiting".to_string(),
            |since| format!("Waited {}", compact_age(since, now_ms())),
        );
        let answer = div().ml_auto().flex_none().typed(Type::Meta);
        let answer = match wait.question {
            Some(_) => answer
                .font_family(fonts::MONO)
                .text_color(t.ink_dim)
                .child(wait.answer()),
            None => answer
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.accent)
                .child(wait.answer()),
        };
        tracked(
            "lead-card",
            div()
                .id("lead-card")
                .relative()
                .w_full()
                .px(zpx(12.0))
                .py(zpx(11.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.warn.opacity(0.4))
                // `bg-q-chip-bg/40`: the chip's 18% warn, at 40%.
                .bg(t.warn.opacity(0.07))
                .cursor_pointer()
                .hover(move |s| s.border_color(t.warn.opacity(0.7)))
                .on_click(self.on_open_card(id, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(crate::features::lead::dock::lead_mark(16.0, t))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Lead Engineer"),
                        ),
                )
                .children(wait.line().map(|line| {
                    div()
                        .mt(zpx(6.0))
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(line.to_string())
                }))
                .child(
                    div()
                        .mt(zpx(8.0))
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(waited_chip(waited, &t))
                        .child(answer),
                ),
        )
        .into_any_element()
    }

    /// `ProjectPipeline`'s `live` for one card on click: its most urgent agent.
    pub(super) fn card_live(&self, view: &WorkstreamView, cx: &App) -> Option<Live> {
        let open = self
            .nav
            .upgrade()
            .map(|n| crate::features::dashboard::picks(n.read(cx), cx))
            .unwrap_or_default();
        let ptys = self
            .services
            .ptys
            .read(cx)
            .last()
            .map_or(&[][..], Vec::as_slice);
        let registry = self
            .services
            .sessions
            .read(cx)
            .last()
            .map_or(&[][..], Vec::as_slice);
        let fleet = fleet::fold(std::slice::from_ref(view), &open, ptys, registry);
        let item = fleet.live.into_iter().next()?;
        Some(Live {
            activity: item.activity,
            session: item.session_id,
            line: item.line,
        })
    }

    /// Click handler that reads the live session before navigating, so `Navigation::go` never
    /// re-enters a borrowed `BoardView`.
    pub(super) fn on_open_card(
        &self,
        id: String,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
        let (board, nav) = (cx.weak_entity(), self.nav.clone());
        move |_, _, cx| {
            let session = board.upgrade().and_then(|b| {
                let b = b.read(cx);
                b.services
                    .workstream(&id, cx)
                    .and_then(|view| b.card_live(&view, cx))
                    .and_then(|live| live.session)
            });
            let _ = nav.update(cx, |n, cx| {
                n.open_workstream(&id, cx);
                if let Some(session) = session {
                    n.select_session_tab(&id, &session, Stage::General, cx);
                }
            });
        }
    }

    /// Attach or Change PR…, Detach PR #N, and Run until met… for a workstream carrying a plan.
    pub(super) fn card_menu(
        &self,
        w: &WorkstreamView,
        _cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut gpui::Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let nav = self.nav.clone();
        let (id, pr) = (w.item.id.clone(), w.item.pr_number);
        move |menu, window, cx| {
            let Some(nav) = nav.upgrade() else {
                return menu;
            };
            let menu = pr_items(sized_menu(menu, window), &nav, &id, pr, true);
            match nav.read(cx).carried_plan(&id) {
                Some(path) => {
                    let target = plan_goal_target(nav.read(cx), &id, &path, cx);
                    let (nav, id) = (nav.clone(), id.clone());
                    menu.item(menu_item("menu:run-until-met", "Run until met…").on_click(
                        move |_, _, cx| {
                            nav.update(cx, |n, cx| {
                                if let Target::Session { id: session } = &target {
                                    let tabs = n.tabs(&id);
                                    if let Some(pane) = tabs.tabs.iter().find_map(|tab| {
                                        (tab.spec.kind == SESSION
                                            && tab.spec.key.as_deref() == Some(session.as_str()))
                                        .then_some(tab.pane)
                                    }) {
                                        tabs.focus_pane(pane);
                                    }
                                }
                                n.open_tab(&id, run_until_met(&path, target.clone()), cx);
                            })
                        },
                    ))
                }
                None => menu,
            }
        }
    }

    /// Reads the plan each of `id`'s session tabs builds, for `plan_goal_target`.
    pub(super) fn want_plan_keys(&self, id: &str, cx: &mut Context<Self>) {
        let Some(keys) = cx.try_global::<Review>().map(|r| r.keys.clone()) else {
            return;
        };
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        let sessions: Vec<String> = nav.read(cx).session_tabs(id).map(str::to_string).collect();
        keys.update(cx, |k, cx| sessions.iter().for_each(|s| k.want(s, cx)));
    }

    fn render_lead_chip(&self, project: &str, cx: &App) -> Option<AnyElement> {
        let lead = self.lead_for(project, cx)?;
        let total = self
            .services
            .workstreams
            .read(cx)
            .last()
            .map(|l| {
                l.iter()
                    .filter(|w| {
                        w.item.project_path == project
                            && Some(&w.item.id) != lead.workstream_id.as_ref()
                    })
                    .count()
            })
            .unwrap_or_default();
        Some(crate::features::lead::render_lead_chip(&lead, total, cx))
    }

    /// `PipelineBoard`: columns share the width, 200 at least, and the row scrolls past that.
    fn render_columns(
        &mut self,
        project: &str,
        frame: &BoardFrame,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let columns = frame.columns();
        let merged = self
            .archived
            .read(cx)
            .last()
            .map(|a| merged_today(a, project))
            .unwrap_or_default();
        let lead = self.lead_wait(project, frame, cx);
        let ask = frame.ask.as_ref();
        div()
            .id("board")
            .flex_1()
            .min_h_0()
            .flex()
            .gap(zpx(14.0))
            .px(zpx(24.0))
            .pt(zpx(12.0))
            .pb(zpx(20.0))
            .overflow_x_scroll()
            .children(Column::ALL.into_iter().map(|column| {
                let cards = columns.get(&column).map_or(&[][..], Vec::as_slice);
                let extra = match column {
                    Column::Merged => merged.len(),
                    Column::Waiting => usize::from(lead.is_some()),
                    _ => 0,
                };
                let count = cards.len() + extra;
                let header = div()
                    .mb(zpx(10.0))
                    .px(zpx(4.0))
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(column.header_dot(count, t))
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(column.label()),
                    )
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .typed(Type::Meta)
                            .text_color(column.count(t))
                            .child(count.to_string()),
                    );
                let list = div()
                    .id(SharedString::from(format!("column-list:{}", column.key())))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.0))
                    .overflow_y_scroll()
                    .when(column == Column::Waiting, |list| {
                        list.children(lead.as_ref().map(|w| self.render_lead_card(w, cx)))
                    })
                    .children(cards.iter().map(|placed| {
                        let ask = ask.filter(|a| a.subject == placed.view.item.id);
                        self.card(placed, column, frame, ask, cx)
                    }))
                    .when(column == Column::Merged, |list| {
                        let nav = self.nav.clone();
                        list.children(merged.iter().take(MERGED_VISIBLE).map(|a| {
                            let key = format!("merged:{}", a.item.id);
                            let nav = nav.clone();
                            tracked(
                                key.clone(),
                                merged_card(&a.item.title, &a.item.branch, cx)
                                    .id(SharedString::from(key))
                                    .relative()
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        let _ = nav.update(cx, |n, cx| n.open_archive(window, cx));
                                    }),
                            )
                        }))
                        .when(merged.len() > MERGED_VISIBLE, |list| {
                            let more = format!("+{} more today", merged.len() - MERGED_VISIBLE);
                            let ink = t.ink;
                            let nav = self.nav.clone();
                            list.child(
                                div()
                                    .id("merged-more")
                                    .py(zpx(6.0))
                                    .flex()
                                    .justify_center()
                                    .cursor_pointer()
                                    .font_family(fonts::MONO)
                                    .typed(Type::Meta)
                                    .text_color(t.ink_4)
                                    .hover(move |s| s.text_color(ink))
                                    .on_click(move |_, window, cx| {
                                        let _ = nav.update(cx, |n, cx| n.open_archive(window, cx));
                                    })
                                    .child(more),
                            )
                        })
                    });
                let col = div()
                    .relative()
                    .flex_1()
                    .min_w(zpx(200.0))
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list);
                tracked_with(|| format!("column:{}", column.key()), col)
            }))
            .into_any_element()
    }

    fn render_triage(&mut self, frame: &BoardFrame, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        div()
            .id("triage")
            .flex_1()
            .overflow_y_scroll()
            .p(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .children(Triage::ALL.into_iter().flat_map(|group| {
                let members: Vec<&WorkstreamView> = frame
                    .shown
                    .iter()
                    .filter(|w| {
                        Triage::of(frame.live_of(&w.item.id).map(|live| live.activity)) == group
                    })
                    .collect();
                (!members.is_empty())
                    .then(|| {
                        std::iter::once(
                            div()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink_dim)
                                .child(group.label())
                                .into_any_element(),
                        )
                        .chain(members.into_iter().map(|w| {
                            let placed = Placed {
                                view: w.clone(),
                                parent_title: None,
                                children: Vec::new(),
                            };
                            self.card(&placed, frame.column(w), frame, None, cx)
                                .into_any_element()
                        }))
                        .collect::<Vec<_>>()
                    })
                    .into_iter()
                    .flatten()
            }))
            .into_any_element()
    }

    fn render_table(&mut self, frame: &BoardFrame, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let cell = |w: f32, text: String| div().w(zpx(w)).flex_none().truncate().child(text);
        div()
            .id("table")
            .flex_1()
            .overflow_y_scroll()
            .p(zpx(16.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(zpx(28.0))
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(cell(220.0, "WORKSTREAM".into()))
                    .child(cell(180.0, "BRANCH".into()))
                    .child(cell(110.0, "PIPELINE".into()))
                    .child(cell(90.0, "STAGE".into()))
                    .child(cell(90.0, "DIFF".into()))
                    .child(cell(60.0, "PR".into())),
            )
            .children(frame.shown.iter().map(|w| {
                let id = w.item.id.clone();
                let column = column_of(w, frame.needs_you(&id));
                let key = format!("card:{id}");
                tracked(
                    key.clone(),
                    hyprlayer_ui::rows::row(
                        SharedString::from(key),
                        hyprlayer_ui::rows::Tier::Standard,
                        cx,
                    )
                    .gap(zpx(8.0))
                    .typed(Type::Ui)
                    .on_click(self.on_open_card(id, cx))
                    .child(
                        cell(220.0, w.item.title.clone())
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(cell(180.0, w.item.branch.clone()).typed(Type::Meta))
                    .child(cell(110.0, column.label().into()))
                    .child(cell(90.0, w.item.stage.as_str().into()))
                    .child(cell(90.0, git_chip(w).unwrap_or_default()).typed(Type::Meta))
                    .child(
                        cell(
                            60.0,
                            w.item
                                .pr_number
                                .map(|n| format!("#{n}"))
                                .unwrap_or_default(),
                        )
                        .typed(Type::Meta),
                    ),
                )
            }))
            .into_any_element()
    }

    pub(crate) fn dump(&self, project: &str, nav: &Navigation, cx: &App) -> Value {
        let frame = self.board_frame(project, Some(nav), cx);
        let columns: serde_json::Map<String, Value> = frame
            .columns()
            .into_iter()
            .map(|(c, ws)| {
                (
                    c.key().to_string(),
                    json!(ws
                        .iter()
                        .map(|p| p.view.item.id.clone())
                        .collect::<Vec<_>>()),
                )
            })
            .collect();
        let blank = frame.all.is_empty();
        json!({
            "view": self.props.view,
            "branches": (!blank).then(|| frame.branches_line()).flatten(),
            "columns": columns,
            "leadCard": self.lead_wait(project, &frame, cx).map(|w| json!({ "line": w.line(), "answer": w.answer() })),
            "blank": blank.then(|| self.blank_dump(project, cx)),
            "picker": self.picker_dump(project),
        })
    }
}

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let Some(project) = self.props.project.clone() else {
            return div().into_any_element();
        };
        let frame = {
            let nav_entity = self.nav.upgrade();
            let nav = nav_entity.as_ref().map(|n| n.read(cx));
            self.board_frame(&project, nav, cx)
        };
        if frame.all.is_empty() {
            return self.render_blank(&project, window, cx);
        }
        let t = tokens(cx);
        let name = self
            .project(&project, cx)
            .map(|p| p.mapped_name)
            .unwrap_or_default();
        let view = self.props.view;
        let option =
            |id: &'static str, label: &'static str, this: BoardMode, cx: &mut Context<Self>| {
                tracked(
                    id,
                    segment(id, view == this, cx)
                        .on_click(cx.listener(move |board, _, _, cx| {
                            board.props.view = this;
                            let _ = board.nav.update(cx, |n, _| {
                                n.state.board_view = this;
                                n.save();
                            });
                            cx.notify();
                        }))
                        .child(label),
                )
            };
        let new_label = match frame.folder {
            true => button("board-new", "New session", Variant::Primary, cx),
            false => with_icon(
                "board-new",
                Key::Branch,
                "New worktree",
                Variant::Primary,
                cx,
            ),
        };
        let header = div()
            .px(zpx(24.0))
            .pt(zpx(18.0))
            .pb(zpx(8.0))
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap_x(zpx(14.0))
            .gap_y(zpx(8.0))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(zpx(10.0))
                    .child(self.render_project_picker(&project, name, window, cx))
                    .children(self.render_lead_chip(&project, cx)),
            )
            .child(
                bordered(cx)
                    .child(option("board-view-triage", "Triage", BoardMode::Triage, cx))
                    .child(option("board-view-board", "Board", BoardMode::Board, cx))
                    .child(option("board-view-table", "Table", BoardMode::Table, cx)),
            )
            .child(tracked(
                "board-new",
                new_label
                    // `Button`'s `px-3 py-1.5` plus the accent border its primary draws.
                    .h_auto()
                    .py(zpx(7.0))
                    .px(zpx(13.0))
                    .gap(zpx(8.0))
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .on_click({
                        let nav = self.nav.clone();
                        move |_, window, cx| {
                            let _ = nav.update(cx, |n, cx| n.new_workstream(window, cx));
                        }
                    }),
            ));
        let body = match view {
            BoardMode::Board => self.render_columns(&project, &frame, cx),
            BoardMode::Triage => self.render_triage(&frame, cx),
            BoardMode::Table => self.render_table(&frame, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().flex().flex_col().child(body)),
            )
            .children(frame.branches_line().map(|line| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(zpx(6.0))
                    .px(zpx(24.0))
                    .pb(zpx(12.0))
                    .typed(Type::Meta)
                    .font_family(fonts::MONO)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Branch, Size::Xs))
                    .child(line)
            }))
            .into_any_element()
    }
}

impl Navigation {
    pub(crate) fn project_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        self.services.project_workstreams(project, cx)
    }

    fn has_project_workstreams(&self, project: &str, cx: &App) -> bool {
        self.workstreams.read(cx).last().is_some_and(|l| {
            l.iter().any(|w| {
                w.item.project_path == project && w.item.status == WorkstreamStatus::Active
            })
        })
    }

    /// The workstream's open session tabs, by session id.
    pub(super) fn session_tabs<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a str> {
        self.state
            .tabs
            .get(id)
            .into_iter()
            .flat_map(|ws| ws.tabs.iter())
            .filter(|tab| tab.spec.kind == SESSION)
            .filter_map(|tab| tab.spec.key.as_deref())
    }

    /// `usePlanPath`: the first plan doc one of the workstream's tabs carries.
    pub(crate) fn carried_plan(&self, id: &str) -> Option<String> {
        (self.state.tabs.get(id)?.tabs.iter())
            .flat_map(|tab| &tab.spec.docs)
            .find(|doc| doc.role == "plan")
            .map(|doc| doc.path.clone())
    }

    pub(crate) fn board_props(&self, project: &str) -> BoardProps {
        BoardProps {
            project: Some(project.to_string()),
            view: self.state.board_view,
            archiving: self.archiving.clone(),
            tab_activity_rev: self.tab_activity_rev,
            tabs_rev: self.tabs_rev,
        }
    }

    pub fn render_board(
        &mut self,
        project: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let known = self
            .projects(cx)
            .map(|list| list.iter().any(|p| p.path == project));
        if known == Some(false) {
            return not_found(project, cx);
        }
        let board_props = self.board_props(project);
        self.board.update(cx, |b, cx| b.sync(board_props, cx));
        let dock_props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| d.sync(dock_props, cx));
        let board = self.board.clone();
        let bypass_cache = Anchors::active(cx) || board.read(cx).picker_open();
        let board_slot: Vec<AnyElement> = if bypass_cache {
            vec![div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(board)
                .into_any_element()]
        } else {
            let renders = board.clone();
            self.board_carry
                .around(
                    AnyView::from(board)
                        .cached(StyleRefinement::default().flex_1().min_h_0().w_full())
                        .into_any_element(),
                    move |cx| renders.read(cx).renders(),
                )
                .into_iter()
                .collect()
        };
        let dock = self.lead_dock.clone();
        if !self.has_project_workstreams(project, cx) {
            let t = tokens(cx);
            return div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(t.surface)
                .children(board_slot)
                .child(dock)
                .into_any_element();
        }
        let board_height = self.lead_dock.read(cx).board_height();
        let overlay = self.lead_overlay.clone();
        let page = tracked(
            "board-page",
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(
                    canvas(
                        move |bounds, window, _| {
                            let visible = bounds.intersect(&window.content_mask().bounds);
                            board_height.set(if visible.is_empty() {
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
                .children(board_slot)
                .child(dock)
                .child(overlay),
        )
        .into_any_element();
        match self.scripts_workstream(cx) {
            Some(ws) => self.with_board_scripts_dock(&ws, page, window, cx),
            None => page,
        }
    }

    pub fn board_dump(&self, cx: &App) -> Value {
        let Some(project) = self.route.project_path() else {
            return Value::Null;
        };
        if self.route.item().is_some() {
            return Value::Null;
        }
        self.board.read(cx).dump(project, self, cx)
    }
}

/// `PageError` with `project_not_found`: a route to a project the server no longer maps.
fn not_found(project: &str, cx: &App) -> AnyElement {
    let error = UiError::from(AppError::from(CoreError::ProjectNotFound {
        path: project.to_string(),
    }));
    div()
        .p(zpx(32.0))
        .child(error::error_note("page-error", &error, None, cx))
        .into_any_element()
}

/// `planGoalTarget`: a live implement session in one of `id`'s tabs building `path`, else a new
/// one with the plan attached.
fn plan_goal_target(nav: &Navigation, id: &str, path: &str, cx: &App) -> Target {
    let keys = cx.try_global::<Review>().map(|r| r.keys.read(cx));
    let builds = |session: &str| {
        let live = live::get(session, cx).is_some_and(|m| {
            m.read(cx)
                .entry()
                .is_some_and(|e| e.stage == Stage::Implement && e.live)
        });
        live && keys.is_some_and(|k| k.get(session).flatten() == Some(path))
    };
    nav.session_tabs(id).find(|s| builds(s)).map_or_else(
        || Target::NewSession {
            stage: Stage::Implement,
            attached: vec![path.to_string()],
        },
        |s| Target::Session { id: s.to_string() },
    )
}

/// `openGoalSheet` from a card.
fn run_until_met(path: &str, target: Target) -> crate::tabs::tree::TabSpec {
    GoalRequest::Start(Box::new(StartRequest {
        source: GoalSource::Plan,
        text: None,
        plan: Some(path.to_string()),
        phases: Vec::new(),
        manual: None,
        spec: None,
        target,
        findings: Vec::new(),
        with_validation: false,
    }))
    .tab()
}
