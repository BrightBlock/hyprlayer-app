//! The project page's board (`ProjectPipeline`): the pipeline columns, triage and table views.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Context, CursorStyle, DispatchPhase, Entity,
    EntityId, FontWeight, HitboxBehavior, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    Subscription, WeakEntity, Window, canvas, div,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_client::error::AppError;
use hyprlayer_core::CoreError;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_models::{
    GoalSource, LeadView, MergeApproval, MergeEntryState, MergeLine, MergePlace, SessionState,
    Stage, WorkstreamStatus, WorktreeMode,
};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use hyprlayer_ui::button::{Variant, button, with_icon};
use hyprlayer_ui::elevation;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{bordered, segment};
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{Anchors, anchor, menu_item, sized_menu, tip, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::error::{self, UiError};
use crate::features::changes::KeptReads;
use crate::features::dashboard::fleet;
use crate::features::dashboard::model::compact_age;
use crate::features::goals::{GoalRequest, StartRequest, Target};
use crate::features::projects::pr_items;
use crate::features::review::Review;
use crate::features::session::live;
use crate::features::session::model::SessionModel;
use crate::format::now_ms;
use crate::keymap::Dismiss;
use crate::navigation::Navigation;
use crate::query::Query;
use crate::services::{Services, agent_title};
use crate::state::merge_line::{
    DragSlot, EntryMatch, LineRole, LineSegment, entry_needs_ok, entry_needs_user, entry_role,
    entry_takes_bar, entry_under_test, find_entry, gap_segment, legal_drop_slots, line_segments,
    merge_foot, queue_number, review_sort_key, waiting_sort_key,
};
use crate::state::{BoardView as BoardMode, TableRows};
use crate::tabs::tree::SESSION;

mod blank;
mod card;
mod merge;
mod picker;
mod practice;
mod row;
mod table;

pub use card::{Cards, place, pr_number};
use card::{Placed, board_columns, merged_card, waited_chip};

pub use crate::navigation::{BoardColumn as Column, column_of};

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
    pub(super) terminal: Option<String>,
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
    pub(super) merge_enabled: bool,
    pub(super) connected: bool,
    pub(super) merge_lines: Vec<MergeLine>,
}

impl BoardFrame {
    pub(super) fn live_of(&self, id: &str) -> Option<&Live> {
        self.live.get(id)
    }

    pub(super) fn needs_you(&self, id: &str) -> bool {
        self.live_of(id)
            .is_some_and(|live| live.activity == fleet::Activity::NeedsYou)
    }

    pub(super) fn merge_entry_for(&self, w: &WorkstreamView) -> Option<EntryMatch<'_>> {
        if !self.merge_enabled {
            return None;
        }
        let m = find_entry(&self.merge_lines, &w.item.id)?;
        let stale_merged = !m.in_line
            && matches!(m.entry.state, MergeEntryState::Merged { .. })
            && pr_number(w) != Some(m.entry.pr_number);
        (!stale_merged).then_some(m)
    }

    pub(super) fn column(&self, w: &WorkstreamView) -> Column {
        let asked = self
            .ask
            .as_ref()
            .is_some_and(|ask| ask.subject == w.item.id);
        if asked || self.needs_you(&w.item.id) {
            return Column::Waiting;
        }
        if let Some(m) = self.merge_entry_for(w) {
            if m.in_line && entry_needs_ok(m.entry) {
                return Column::Waiting;
            }
            if matches!(m.entry.state, MergeEntryState::Merged { .. }) {
                return Column::Merged;
            }
        }
        column_of(w, false)
    }

    pub(super) fn columns(&self) -> BTreeMap<Column, Vec<Placed>> {
        let mut columns = board_columns(
            &self.shown,
            |w| self.column(w),
            |w| {
                self.ask
                    .as_ref()
                    .is_some_and(|ask| ask.subject == w.item.id)
                    || self.merge_entry_for(w).is_some()
            },
        );
        if self.merge_enabled && !self.merge_lines.is_empty() {
            if let Some(review) = columns.get_mut(&Column::Review) {
                review.sort_by_key(|p| review_sort_key(&self.merge_lines, &p.view.item.id));
            }
            if let Some(waiting) = columns.get_mut(&Column::Waiting) {
                waiting.sort_by_key(|p| waiting_sort_key(&self.merge_lines, &p.view.item.id));
            }
        }
        if let Some(merged) = columns.get_mut(&Column::Merged) {
            merged.sort_by(|a, b| {
                let at = |p: &Placed| {
                    self.merge_entry_for(&p.view)
                        .and_then(|m| match m.entry.state {
                            MergeEntryState::Merged { at } => Some(at),
                            _ => None,
                        })
                        .unwrap_or(p.view.item.updated_at)
                };
                at(b).total_cmp(&at(a))
            });
        }
        columns
    }

    fn branches_line(&self) -> Option<String> {
        let branches = self
            .all
            .iter()
            .filter(|w| w.item.worktree_mode != WorktreeMode::Folder)
            .map(|w| w.item.branch.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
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
const HEADING_BASIS: f32 = 220.0;
pub(super) const COLUMN_GAP: f32 = 28.0;
const COLUMN_MIN_WIDTH: f32 = 184.0;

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

    fn key(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs_you",
            Self::Failed => "failed",
            Self::Finished => "finished",
            Self::Running => "running",
            Self::Idle => "idle",
        }
    }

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

    fn for_workstream(frame: &BoardFrame, w: &WorkstreamView) -> Self {
        if frame
            .merge_entry_for(w)
            .and_then(entry_needs_user)
            .is_some()
        {
            return Self::NeedsYou;
        }
        Self::of(frame.live_of(&w.item.id).map(|live| live.activity))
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
    pub table_rows: TableRows,
    pub details_hidden: bool,
    /// The page's width beside the rail and sidebar, in whole px: the table picks its columns
    /// from it.
    pub page_width: u32,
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
    /// Repaints the table once a second while a row's turn runs.
    table_tick: Option<gpui::Task<()>>,
    /// The table row the detail column shows: an agent's session or terminal, or a workstream.
    table_selected: Option<String>,
    drag: merge::BoardDrag,
    geometry: merge::ReviewGeometry,
    board_scroll: ScrollHandle,
    review_scroll: ScrollHandle,
    table_scroll: ScrollHandle,
    wanted: Option<String>,
    practice_board_scroll: ScrollHandle,
    practice_review_scroll: ScrollHandle,
    pub(crate) focus: gpui::FocusHandle,
    kept_reads: Entity<KeptReads>,
    pending_move: Option<Vec<MergeLine>>,
    suppress_click: bool,
    detail_popover: Option<merge::DetailPopover>,
    pub(super) detail_anchors: merge::DetailAnchors,
    context_menu: Option<WeakEntity<PopupMenu>>,
    practice: Option<(
        Entity<crate::features::tour::practice::PracticeBoard>,
        Subscription,
    )>,
    _subscriptions: Vec<Subscription>,
}

impl BoardView {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
        leads: Entity<Query<(), Vec<LeadView>>>,
        kept_reads: Entity<KeptReads>,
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
            cx.observe(&services.merge_lines, |this, _, cx| {
                this.sync_subscriptions(cx);
                cx.notify();
            }),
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
            kept_reads,
            cards: Cards::default(),
            project_picker: None,
            props: BoardProps::default(),
            active: false,
            sync_signal,
            renders: 0,
            model_observers: HashMap::new(),
            table_tick: None,
            table_selected: None,
            drag: merge::BoardDrag::Idle,
            geometry: merge::ReviewGeometry::default(),
            board_scroll: ScrollHandle::new(),
            review_scroll: ScrollHandle::new(),
            table_scroll: ScrollHandle::new(),
            wanted: None,
            practice_board_scroll: ScrollHandle::new(),
            practice_review_scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            pending_move: None,
            suppress_click: false,
            detail_popover: None,
            detail_anchors: Rc::default(),
            context_menu: None,
            practice: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn set_practice(
        &mut self,
        practice: Option<Entity<crate::features::tour::practice::PracticeBoard>>,
        cx: &mut Context<Self>,
    ) {
        let same = match (&self.practice, &practice) {
            (Some((cur, _)), Some(next)) => cur.entity_id() == next.entity_id(),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.drag = merge::BoardDrag::Idle;
        self.detail_popover = None;
        self.context_menu = None;
        self.pending_move = None;
        self.practice_review_scroll = ScrollHandle::new();
        self.practice_board_scroll = ScrollHandle::new();
        self.practice = practice.map(|p| {
            let sub = cx.observe(&p, |_, _, cx| cx.notify());
            (p, sub)
        });
        if self.practice.is_none() {
            self.sync_signal.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn active_project(&self) -> Option<String> {
        if self.is_practice() {
            Some(crate::features::tour::practice::PRACTICE_PROJECT.to_string())
        } else {
            self.props.project.clone()
        }
    }

    fn active_view(&self) -> BoardMode {
        if self.is_practice() {
            BoardMode::Board
        } else {
            self.props.view
        }
    }

    fn active_board_scroll(&self) -> &ScrollHandle {
        if self.is_practice() {
            &self.practice_board_scroll
        } else {
            &self.board_scroll
        }
    }

    fn active_review_scroll(&self) -> &ScrollHandle {
        if self.is_practice() {
            &self.practice_review_scroll
        } else {
            &self.review_scroll
        }
    }

    pub fn scroll_offsets(&self) -> (f32, f32) {
        (
            f32::from(self.active_board_scroll().offset().x),
            f32::from(self.active_review_scroll().offset().y),
        )
    }

    pub fn set_scroll_offsets(&self, x: f32, y: f32) {
        self.active_board_scroll()
            .set_offset(gpui::point(gpui::px(x), gpui::px(0.0)));
        self.active_review_scroll()
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(y)));
    }

    pub(super) fn is_practice(&self) -> bool {
        self.practice.is_some()
    }

    pub(super) fn practice_preview(
        &self,
        id: &str,
        cx: &App,
    ) -> Option<hyprlayer_models::MergeJoinPreview> {
        self.practice.as_ref()?.0.read(cx).preview(id)
    }

    pub(super) fn practice_pr_status(
        &self,
        id: &str,
        cx: &App,
    ) -> Option<hyprlayer_core::pr::PrStatus> {
        self.practice.as_ref()?.0.read(cx).pr_status(id)
    }

    pub(crate) fn scroll_to_column(
        &mut self,
        column: Column,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let scroll = self.active_board_scroll().clone();
        let max_x = f32::from(scroll.max_offset().x);
        if max_x <= 0.0 {
            return;
        }
        let target_x = if column == Column::Merged {
            max_x
        } else {
            let zoom = f32::from(window.rem_size()) / hyprlayer_ui::scale::BASE_REM;
            let col_idx = Column::ALL.iter().position(|&c| c == column).unwrap_or(0) as f32;
            let col_right = (24.0 + (col_idx + 1.0) * 214.0 + col_idx * COLUMN_GAP + 24.0) * zoom;
            let board_w = f32::from(scroll.bounds().size.width);
            (col_right - board_w).clamp(0.0, max_x)
        };
        scroll.set_offset(gpui::point(gpui::px(-target_x), gpui::px(0.0)));
        cx.notify();
    }

    pub(crate) fn show_item(&mut self, workstream: String, cx: &mut Context<Self>) {
        self.wanted = Some(workstream);
        cx.notify();
    }

    fn scroll_to_wanted(&mut self, columns: &BTreeMap<Column, Vec<Placed>>) {
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        let found = Column::ALL.iter().enumerate().find_map(|(at, column)| {
            let cards = columns.get(column)?;
            let card = cards.iter().position(|p| p.view.item.id == wanted)?;
            Some((at, *column, card))
        });
        let (at, card) = match found {
            Some((at, Column::Review, card)) => (Some(at), Some(card)),
            Some((at, _, _)) => (Some(at), None),
            None => (Column::ALL.iter().position(|c| *c == Column::Review), None),
        };
        if let Some(at) = at {
            self.board_scroll.scroll_to_item(at);
        }
        if let Some(card) = card {
            self.review_scroll.scroll_to_item(card);
        }
    }

    fn sync_subscriptions(&mut self, cx: &mut Context<Self>) {
        if !self.active || self.is_practice() {
            return;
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

    pub(crate) fn picker_open(&self) -> bool {
        self.project_picker.is_some()
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_active()
    }

    pub(crate) fn has_detail_popover(&self) -> bool {
        self.detail_popover.is_some()
    }

    pub(crate) fn context_menu_open(&self) -> bool {
        self.context_menu
            .as_ref()
            .is_some_and(|m| m.upgrade().is_some())
    }

    pub(crate) fn close_detail_popover(&mut self, cx: &mut Context<Self>) {
        if self.detail_popover.take().is_some() {
            cx.notify();
        }
    }

    pub fn toggle_detail_popover(&mut self, workstream_id: String, cx: &mut Context<Self>) {
        if self
            .detail_popover
            .as_ref()
            .is_some_and(|p| p.workstream_id == workstream_id)
        {
            self.detail_popover = None;
        } else {
            self.drag = merge::BoardDrag::Idle;
            self.project_picker = None;
            self.detail_popover = Some(merge::DetailPopover::new(workstream_id));
            let _ = self
                .nav
                .update(cx, |n, cx| n.note_detail_popover_opened(cx));
        }
        cx.notify();
    }

    pub(super) fn mark_detail_copied(&mut self, cx: &mut Context<Self>) {
        let Some(popover) = &mut self.detail_popover else {
            return;
        };
        popover.copied = true;
        popover.copy_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |b, cx| {
                if let Some(p) = &mut b.detail_popover {
                    p.copied = false;
                    p.copy_reset = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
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
        if self.is_practice() {
            return;
        }
        let activating = !self.active;
        self.active = true;
        if self.props != props || activating {
            if self.props.project != props.project {
                self.project_picker = None;
                self.drag = merge::BoardDrag::Idle;
                self.detail_popover = None;
                self.context_menu = None;
                self.pending_move = None;
                self.review_scroll = ScrollHandle::new();
                self.cards.set_project(props.project.as_deref());
                if props.project.is_none() {
                    self.model_observers.clear();
                }
            } else if self.props.view != props.view {
                self.detail_popover = None;
                self.review_scroll = ScrollHandle::new();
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
        self.drag = merge::BoardDrag::Idle;
        self.detail_popover = None;
        self.context_menu = None;
        self.pending_move = None;
        self.review_scroll = ScrollHandle::new();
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
        if let Some((p, _)) = &self.practice {
            return practice::practice_frame(p.read(cx));
        }
        let all = self.project_workstreams(project, cx);
        let lead = self.lead_for(project, cx);
        let main = lead.as_ref().and_then(|l| l.workstream_id.as_ref());
        let shown: Vec<WorkstreamView> = all
            .iter()
            .filter(|w| !w.item.lead && Some(&w.item.id) != main)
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
                        terminal: item.terminal_id,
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
        let merge_enabled = !folder && self.services.merge_lines.read(cx).enabled(cx);
        let connected = self.services.merge_lines.read(cx).connected(cx);
        let merge_lines = if !merge_enabled {
            Vec::new()
        } else if let Some(pending) = &self.pending_move {
            pending.clone()
        } else {
            self.services
                .merge_lines
                .read(cx)
                .lines_for(project, cx)
                .to_vec()
        };
        BoardFrame {
            all,
            shown,
            live,
            ask,
            folder,
            driving,
            merge_enabled,
            connected,
            merge_lines,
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
            line: entry
                .map(|e| fleet::pending_line(e, fleet::naming(e, &|id| agent_title(id, cx)))),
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
                .font_family(fonts::mono().family)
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
                .border_color(t.edge)
                .bg(t.panel)
                .shadow(elevation::card(cx))
                .cursor_pointer()
                .hover(move |s| s.border_color(t.ink_dim.opacity(0.5)))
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
            terminal: item.terminal_id,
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
            let suppressed = board
                .update(cx, |b, _| {
                    b.is_practice() || std::mem::take(&mut b.suppress_click)
                })
                .unwrap_or(false);
            if suppressed {
                return;
            }
            let session = board.upgrade().and_then(|b| {
                let b = b.read(cx);
                b.services
                    .workstream(&id, cx)
                    .and_then(|view| b.card_live(&view, cx))
                    .and_then(|live| live.session)
            });
            let _ = nav.update(cx, |n, cx| {
                n.open_agent(&id, session.as_deref(), cx);
            });
        }
    }

    fn begin_drag_candidate(&mut self, seed: merge::DragSeed, origin: Point<Pixels>) {
        let bounds = self
            .geometry
            .card_bounds
            .borrow()
            .get(&seed.workstream_id)
            .copied();
        let (grab_offset, card_size) = bounds.map_or_else(
            || {
                (
                    gpui::point(gpui::px(40.0), gpui::px(24.0)),
                    gpui::size(gpui::px(210.0), gpui::px(86.0)),
                )
            },
            |b| (origin - b.origin, b.size),
        );
        self.drag = merge::BoardDrag::Pending(merge::DragCandidate {
            workstream_id: seed.workstream_id,
            title: seed.title,
            branch: seed.branch,
            pr_number: seed.pr_number,
            foot: seed.foot,
            column_dot: seed.column_dot,
            has_bar: seed.has_bar,
            origin,
            grab_offset,
            card_size,
        });
    }

    pub(crate) fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.drag, merge::BoardDrag::Idle) {
            self.drag = merge::BoardDrag::Idle;
            cx.notify();
        }
    }

    fn on_drag_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let scroll = self.active_review_scroll().clone();
        let merge::BoardDrag::Active(drag) = &mut self.drag else {
            return;
        };
        if !self
            .geometry
            .review_bounds
            .get()
            .is_some_and(|b| b.contains(&event.position))
        {
            return;
        }
        let scroll_y = scroll
            .offset()
            .y
            .clamp(-scroll.max_offset().y, gpui::px(0.0));
        let last = self.geometry.drawn_scroll_y.get();
        if scroll_y != last {
            let dy = scroll_y - last;
            self.geometry.shift_cards(dy);
            drag.origin.y += dy;
            drag.drawn_hover = false;
            self.geometry.drawn_scroll_y.set(scroll_y);
        }
        cx.notify();
    }

    fn current_board_frame(&self, project: &str, cx: &App) -> BoardFrame {
        let nav_entity = self.nav.upgrade();
        let nav = nav_entity.as_ref().map(|n| n.read(cx));
        self.board_frame(project, nav, cx)
    }

    fn review_ids_from(columns: &BTreeMap<Column, Vec<Placed>>) -> Vec<String> {
        columns
            .get(&Column::Review)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|p| p.view.item.id.clone())
            .collect()
    }

    fn compute_drag_slots(
        &self,
        lines: &[MergeLine],
        review_order: &[String],
        workstream_id: &str,
        started_in_line: bool,
        cx: &App,
    ) -> Option<(Option<usize>, Vec<DragSlot>, usize, usize)> {
        let original_index = review_order.iter().position(|id| id == workstream_id)?;
        let matched = find_entry(lines, workstream_id);
        let now_in_line = matched.is_some_and(|m| m.in_line);
        if now_in_line != started_in_line
            || (now_in_line
                && matched.is_some_and(|m| entry_under_test(m.entry) || entry_needs_ok(m.entry)))
        {
            return None;
        }
        let remaining: Vec<String> = review_order
            .iter()
            .filter(|id| id.as_str() != workstream_id)
            .cloned()
            .collect();
        let preview = self.join_preview_for(workstream_id, cx);
        let slots = legal_drop_slots(&remaining, lines, workstream_id, preview.as_ref());
        let target = slots.first()?.target.as_str();
        let queue_end = remaining
            .iter()
            .rposition(|id| {
                find_entry(lines, id)
                    .is_some_and(|m| m.line.target == target && entry_takes_bar(m.entry, m.in_line))
            })
            .map_or(0, |last| last + 1);
        let failed_end = queue_end
            + remaining[queue_end..]
                .iter()
                .take_while(|id| {
                    find_entry(lines, id).is_some_and(|m| {
                        m.line.target == target
                            && !m.in_line
                            && !matches!(m.entry.state, MergeEntryState::Merged { .. })
                    })
                })
                .count();
        Some((Some(original_index), slots, queue_end, failed_end))
    }

    fn reconcile_drag(
        &mut self,
        frame: &BoardFrame,
        review_order: &[String],
        record_drawn: bool,
        window: &Window,
        cx: &App,
    ) -> bool {
        let order_changed = *self.geometry.review_order.borrow() != review_order;
        *self.geometry.review_order.borrow_mut() = review_order.to_vec();
        let board_active =
            frame.merge_enabled && frame.connected && self.active_view() == BoardMode::Board;
        match &self.drag {
            merge::BoardDrag::Idle => return false,
            merge::BoardDrag::Pending(cand) => {
                if !board_active || !review_order.iter().any(|id| id == &cand.workstream_id) {
                    self.drag = merge::BoardDrag::Idle;
                }
                return false;
            }
            merge::BoardDrag::Active(_) => {}
        }
        if !board_active {
            self.drag = merge::BoardDrag::Idle;
            return false;
        }
        let (ws_id, started_in_line) = match &self.drag {
            merge::BoardDrag::Active(d) => (d.workstream_id.clone(), d.started_in_line),
            _ => return false,
        };
        let Some((original_index, slots, queue_end, failed_end)) = self.compute_drag_slots(
            &frame.merge_lines,
            review_order,
            &ws_id,
            started_in_line,
            cx,
        ) else {
            self.drag = merge::BoardDrag::Idle;
            return false;
        };
        let matched = find_entry(&frame.merge_lines, &ws_id);
        let foot = matched.map(|m| merge_foot(m, now_ms()));
        let has_bar = matched.is_some_and(|m| entry_takes_bar(m.entry, m.in_line));
        if let merge::BoardDrag::Active(drag) = &mut self.drag {
            drag.slots = slots;
            drag.queue_end = queue_end;
            drag.failed_end = failed_end;
            drag.original_index = original_index;
            drag.foot = foot;
            drag.has_bar = has_bar;
            drag.hover = self.geometry.resolve_drop(
                drag.pointer,
                drag.origin,
                &drag.workstream_id,
                &drag.slots,
                drag.queue_end,
                drag.failed_end,
                drag.started_in_line,
                drag.original_index,
                window,
            );
            if record_drawn {
                drag.drawn_slot = drag.hovered_slot();
                drag.drawn_hover = true;
            }
        }
        order_changed
    }

    fn on_board_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            if !matches!(self.drag, merge::BoardDrag::Idle) {
                self.drag = merge::BoardDrag::Idle;
                cx.notify();
            }
            return;
        }
        match &mut self.drag {
            merge::BoardDrag::Idle => {}
            merge::BoardDrag::Pending(cand) => {
                if !merge::moved_past_threshold(cand.origin, event.position, window) {
                    return;
                }
                let ws_id = cand.workstream_id.clone();
                let origin = cand.origin;
                let Some(project) = self.active_project() else {
                    self.drag = merge::BoardDrag::Idle;
                    return;
                };
                let frame = self.current_board_frame(&project, cx);
                if !frame.merge_enabled
                    || !frame.connected
                    || self.active_view() != BoardMode::Board
                {
                    self.drag = merge::BoardDrag::Idle;
                    return;
                }
                let review_order = Self::review_ids_from(&frame.columns());
                *self.geometry.review_order.borrow_mut() = review_order.clone();
                let started_in_line =
                    find_entry(&frame.merge_lines, &ws_id).is_some_and(|m| m.in_line);
                let Some((original_index, slots, queue_end, failed_end)) = self.compute_drag_slots(
                    &frame.merge_lines,
                    &review_order,
                    &ws_id,
                    started_in_line,
                    cx,
                ) else {
                    self.drag = merge::BoardDrag::Idle;
                    return;
                };
                let hover = self.geometry.resolve_drop(
                    event.position,
                    origin,
                    &ws_id,
                    &slots,
                    queue_end,
                    failed_end,
                    started_in_line,
                    original_index,
                    window,
                );
                let merge::BoardDrag::Pending(cand) =
                    std::mem::replace(&mut self.drag, merge::BoardDrag::Idle)
                else {
                    return;
                };
                self.drag = merge::BoardDrag::Active(merge::ActiveDrag {
                    workstream_id: cand.workstream_id,
                    title: cand.title,
                    branch: cand.branch,
                    pr_number: cand.pr_number,
                    foot: cand.foot,
                    column_dot: cand.column_dot,
                    has_bar: cand.has_bar,
                    origin: cand.origin,
                    pointer: event.position,
                    grab_offset: cand.grab_offset,
                    card_size: cand.card_size,
                    slots,
                    queue_end,
                    failed_end,
                    hover,
                    drawn_slot: None,
                    drawn_hover: false,
                    original_index,
                    started_in_line,
                });
                cx.notify();
            }
            merge::BoardDrag::Active(drag) => {
                if drag.pointer != event.position {
                    drag.pointer = event.position;
                    drag.drawn_hover = false;
                }
                if let Some(project) = self.active_project() {
                    let frame = self.current_board_frame(&project, cx);
                    let review_order = Self::review_ids_from(&frame.columns());
                    self.reconcile_drag(&frame, &review_order, false, window, cx);
                }
                cx.notify();
            }
        }
    }

    fn on_board_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let taken = std::mem::replace(&mut self.drag, merge::BoardDrag::Idle);
        let merge::BoardDrag::Active(drag) = taken else {
            return;
        };
        self.suppress_click = true;
        let weak = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |this, _| this.suppress_click = false);
        });
        let Some(project) = self.active_project() else {
            cx.notify();
            return;
        };
        let frame = self.current_board_frame(&project, cx);
        if !frame.merge_enabled || !frame.connected || self.active_view() != BoardMode::Board {
            cx.notify();
            return;
        }
        let review_order = Self::review_ids_from(&frame.columns());
        *self.geometry.review_order.borrow_mut() = review_order.clone();
        let Some((original_index, slots, queue_end, failed_end)) = self.compute_drag_slots(
            &frame.merge_lines,
            &review_order,
            &drag.workstream_id,
            drag.started_in_line,
            cx,
        ) else {
            cx.notify();
            return;
        };
        let slot = if drag.drawn_hover && event.position == drag.pointer {
            drag.drawn_slot.and_then(|drawn| {
                slots
                    .iter()
                    .find(|s| s.target == drawn.target && s.place == drawn.place)
                    .cloned()
            })
        } else {
            match self.geometry.resolve_drop(
                event.position,
                drag.origin,
                &drag.workstream_id,
                &slots,
                queue_end,
                failed_end,
                drag.started_in_line,
                original_index,
                window,
            ) {
                merge::DropHover::Legal(idx) => slots.get(idx).cloned(),
                _ => None,
            }
        };
        let Some(slot) = slot else {
            cx.notify();
            return;
        };
        self.pending_move = Some(merge::optimistic_apply_move(
            &frame.merge_lines,
            &project,
            &drag.workstream_id,
            &slot.target,
            &slot.place,
            &drag.title,
            drag.pr_number,
        ));
        if drag.started_in_line {
            self.queue_move(drag.workstream_id, slot.place, cx);
        } else {
            self.queue_join(
                drag.workstream_id,
                drag.title,
                drag.pr_number,
                slot.place,
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn queue_join(
        &mut self,
        id: String,
        title: String,
        pr_number: u32,
        place: MergePlace,
        cx: &mut Context<Self>,
    ) {
        if let Some((p, _)) = &self.practice {
            p.update(cx, |p, cx| p.join(&id, &place, cx));
            self.pending_move = None;
            cx.notify();
            return;
        }
        let (board, nav) = (cx.weak_entity(), self.nav.clone());
        self.services.merge_lines.update(cx, |ml, cx| {
            ml.join(
                crate::state::merge_line::JoinRequest {
                    workstream_id: id,
                    title,
                    pr_number,
                    place,
                    method: None,
                },
                move |result, cx| {
                    let _ = board.update(cx, |b, cx| {
                        b.pending_move = None;
                        cx.notify();
                    });
                    if let Err(err) = result {
                        merge::approve_error_toast(&nav, &err, cx);
                    }
                },
                cx,
            );
        });
    }

    pub(super) fn queue_move(&mut self, id: String, place: MergePlace, cx: &mut Context<Self>) {
        if let Some((p, _)) = &self.practice {
            p.update(cx, |p, cx| p.move_entry(&id, &place, cx));
            self.pending_move = None;
            cx.notify();
            return;
        }
        let (board, nav) = (cx.weak_entity(), self.nav.clone());
        self.services.merge_lines.update(cx, |ml, cx| {
            ml.move_entry(
                id,
                place,
                move |result, cx| {
                    let _ = board.update(cx, |b, cx| {
                        b.pending_move = None;
                        cx.notify();
                    });
                    if let Err(err) = result {
                        merge::approve_error_toast(&nav, &err, cx);
                    }
                },
                cx,
            );
        });
    }

    pub(super) fn queue_take_out(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some((p, _)) = &self.practice {
            p.update(cx, |p, cx| p.take_out(&id, cx));
            cx.notify();
            return;
        }
        let nav = self.nav.clone();
        self.services.merge_lines.update(cx, |ml, cx| {
            ml.take_out(
                id,
                move |result, cx| {
                    if let Err(err) = result {
                        merge::approve_error_toast(&nav, &err, cx);
                    }
                },
                cx,
            );
        });
    }

    pub(super) fn queue_approve(
        &mut self,
        project_path: String,
        target: String,
        approval: MergeApproval,
        cx: &mut Context<Self>,
    ) {
        if let Some((p, _)) = &self.practice {
            p.update(cx, |p, cx| p.approve(&approval, cx));
            cx.notify();
            return;
        }
        let nav = self.nav.clone();
        self.services.merge_lines.update(cx, |ml, cx| {
            ml.approve(
                project_path,
                target,
                approval,
                move |result, cx| {
                    if let Err(err) = result {
                        merge::approve_error_toast(&nav, &err, cx);
                    }
                },
                cx,
            );
        });
    }

    pub(super) fn queue_resume(
        &mut self,
        project_path: String,
        target: String,
        approval: Option<MergeApproval>,
        cx: &mut Context<Self>,
    ) {
        if let Some((p, _)) = &self.practice {
            p.update(cx, |p, cx| p.resume(cx));
            cx.notify();
            return;
        }
        let nav = self.nav.clone();
        self.services.merge_lines.update(cx, |ml, cx| {
            ml.resume(
                project_path,
                target,
                approval,
                move |result, cx| {
                    if let Err(err) = result {
                        merge::approve_error_toast(&nav, &err, cx);
                    }
                },
                cx,
            );
        });
    }

    /// Attach or Change PR…, Detach PR #N, and Run until met… for a workstream carrying a plan.
    pub(super) fn card_menu(
        &self,
        w: &WorkstreamView,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut gpui::Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (nav, board) = (self.nav.clone(), cx.weak_entity());
        let (id, title, attached_pr, merge_pr, project_path) = (
            w.item.id.clone(),
            w.item.title.clone(),
            w.item.pr_number,
            pr_number(w),
            w.item.project_path.clone(),
        );
        move |menu, window, cx| {
            let menu_weak = cx.weak_entity();
            let menu_id = cx.entity_id();
            let _ = board.update(cx, |b, cx| {
                b.context_menu = Some(menu_weak);
                cx.notify();
            });
            let dismiss_board = board.clone();
            cx.subscribe_self(move |_, _: &gpui::DismissEvent, cx| {
                let _ = dismiss_board.update(cx, |b, cx| {
                    if b.context_menu
                        .as_ref()
                        .is_some_and(|m| m.entity_id() == menu_id)
                    {
                        b.context_menu = None;
                    }
                    cx.notify();
                });
            })
            .detach();
            let (menu, pending_preview) = build_card_menu(
                menu,
                &nav,
                &board,
                &id,
                &title,
                attached_pr,
                merge_pr,
                &project_path,
                window,
                cx,
            );
            if let Some(query) = pending_preview {
                let (nav, board) = (nav.clone(), board.clone());
                let (id, title, project_path) = (id.clone(), title.clone(), project_path.clone());
                let rebuilt = Rc::new(Cell::new(false));
                cx.observe_in(&query, window, move |menu, query, window, cx| {
                    if rebuilt.get() || query.read(cx).last().and_then(|o| o.as_ref()).is_none() {
                        return;
                    }
                    rebuilt.set(true);
                    let (nav, board_ref) = (nav.clone(), board.clone());
                    let (id, title, project_path) =
                        (id.clone(), title.clone(), project_path.clone());
                    menu.rebuild(window, cx, move |menu, window, cx| {
                        build_card_menu(
                            menu,
                            &nav,
                            &board_ref,
                            &id,
                            &title,
                            attached_pr,
                            merge_pr,
                            &project_path,
                            window,
                            cx,
                        )
                        .0
                    });
                    let _ = board.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
            menu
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
        columns: BTreeMap<Column, Vec<Placed>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let merged = if self.is_practice() {
            Vec::new()
        } else {
            self.archived
                .read(cx)
                .last()
                .map(|a| merged_today(a, project))
                .unwrap_or_default()
        };
        let lead = (!self.is_practice())
            .then(|| self.lead_wait(project, frame, cx))
            .flatten();
        let ask = frame.ask.as_ref();
        self.scroll_to_wanted(&columns);
        self.geometry.clear_cards();
        div()
            .id("board")
            .flex_1()
            .min_h_0()
            .flex()
            .gap(zpx(COLUMN_GAP))
            .px(zpx(24.0))
            .pt(zpx(12.0))
            .pb(zpx(20.0))
            .overflow_x_scroll()
            .track_scroll(self.active_board_scroll())
            .children(Column::ALL.into_iter().map(|column| {
                let cards = columns.get(&column).map_or(&[][..], Vec::as_slice);
                let extra = match column {
                    Column::Merged => merged.len(),
                    Column::Waiting => usize::from(lead.is_some()),
                    _ => 0,
                };
                let count = cards.len() + extra;
                let dragged_id = (column == Column::Review)
                    .then(|| self.drag.dragged_id())
                    .flatten();
                let gap_slot = (column == Column::Review)
                    .then(|| self.drag.hovered_slot().cloned())
                    .flatten();
                let gap_index = gap_slot.as_ref().map(|s| s.visual_index);
                let gap_height = self
                    .drag
                    .active()
                    .map_or(gpui::px(86.0), |d| d.card_size.height);
                let visible_cards: Vec<&Placed> = cards
                    .iter()
                    .filter(|p| dragged_id != Some(p.view.item.id.as_str()))
                    .collect();
                let projected_lines = gap_slot.as_ref().zip(self.drag.active()).map(|(slot, d)| {
                    merge::optimistic_apply_move(
                        &frame.merge_lines,
                        project,
                        &d.workstream_id,
                        &slot.target,
                        &slot.place,
                        &d.title,
                        d.pr_number,
                    )
                });
                let numbered_lines = projected_lines
                    .as_deref()
                    .unwrap_or(frame.merge_lines.as_slice());
                let line_inputs: Vec<(Option<&str>, Option<LineRole>)> =
                    if frame.merge_enabled && matches!(column, Column::Review | Column::Waiting) {
                        visible_cards
                            .iter()
                            .map(|p| {
                                find_entry(&frame.merge_lines, &p.view.item.id)
                                    .filter(|m| entry_takes_bar(m.entry, m.in_line))
                                    .map(|m| {
                                        (
                                            Some(m.line.target.as_str()),
                                            Some(entry_role(m.line, m.entry)),
                                        )
                                    })
                                    .unwrap_or((None, None))
                            })
                            .collect()
                    } else {
                        vec![(None, None); visible_cards.len()]
                    };
                let gap_info = gap_slot
                    .as_ref()
                    .map(|s| (s.visual_index, s.target.as_str()));
                let mut segments: Vec<Option<LineSegment>> = line_segments(&line_inputs, gap_info);
                for (placed, seg) in visible_cards.iter().zip(segments.iter_mut()) {
                    if let Some(seg) = seg
                        && let Some(m) = find_entry(numbered_lines, &placed.view.item.id)
                        && let Some(n) = queue_number(m.line, &placed.view.item.id)
                    {
                        seg.number = n;
                    }
                }
                let gap_seg = gap_slot.as_ref().map(|slot| {
                    let n = dragged_id
                        .and_then(|id| {
                            find_entry(numbered_lines, id).and_then(|m| queue_number(m.line, id))
                        })
                        .unwrap_or_default();
                    gap_segment(&line_inputs, slot.visual_index, &slot.target, n)
                });
                let has_line = segments.iter().any(Option::is_some) || gap_seg.is_some();
                let placeholder_index = (column == Column::Review && gap_seg.is_none())
                    .then(|| {
                        self.drag
                            .active()
                            .and_then(|d| d.original_index)
                            .map(|i| i.min(visible_cards.len()))
                    })
                    .flatten();
                let mut rendered_cards: Vec<AnyElement> = Vec::with_capacity(
                    visible_cards.len()
                        + usize::from(gap_seg.is_some() || placeholder_index.is_some()),
                );
                for (idx, (placed, seg)) in visible_cards.iter().zip(segments).enumerate() {
                    if gap_index == Some(idx)
                        && let Some(gap_seg) = gap_seg
                    {
                        rendered_cards.push(merge::render_drag_gap(gap_height, gap_seg, &t));
                    } else if placeholder_index == Some(idx) {
                        rendered_cards
                            .push(div().flex_none().w_full().h(gap_height).into_any_element());
                    }
                    let ask = ask.filter(|a| a.subject == placed.view.item.id);
                    let card_el = self.card(placed, column, frame, ask, seg, cx);
                    let number = seg.filter(|s| s.number > 0).map(|seg| {
                        merge::render_left_number(
                            seg.role,
                            seg.number,
                            format!("merge-number:{}:{}", placed.view.item.id, seg.number),
                            &t,
                        )
                    });
                    if column == Column::Review && frame.merge_enabled {
                        let card_bounds = self.geometry.card_bounds.clone();
                        let ws_id = placed.view.item.id.clone();
                        rendered_cards.push(
                            div()
                                .relative()
                                .w_full()
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            card_bounds.borrow_mut().insert(ws_id.clone(), bounds);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                                .child(card_el)
                                .children(number)
                                .into_any_element(),
                        );
                    } else if let Some(number) = number {
                        rendered_cards.push(
                            div()
                                .relative()
                                .w_full()
                                .child(card_el)
                                .child(number)
                                .into_any_element(),
                        );
                    } else {
                        rendered_cards.push(card_el);
                    }
                }
                if gap_index == Some(visible_cards.len())
                    && let Some(gap_seg) = gap_seg
                {
                    rendered_cards.push(merge::render_drag_gap(gap_height, gap_seg, &t));
                } else if placeholder_index == Some(visible_cards.len()) {
                    rendered_cards
                        .push(div().flex_none().w_full().h(gap_height).into_any_element());
                }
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
                            .font_family(fonts::mono().family)
                            .typed(Type::Meta)
                            .text_color(column.count(t))
                            .child(count.to_string()),
                    );
                let review_bounds = (column == Column::Review).then(|| {
                    (
                        self.geometry.review_bounds.clone(),
                        self.geometry.review_hitbox.clone(),
                        self.geometry.drawn_scroll_y.clone(),
                        self.active_review_scroll().clone(),
                    )
                });
                let list = div()
                    .id(SharedString::from(format!(
                        "column-list:{project}:{}",
                        column.key()
                    )))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.0))
                    .when(has_line, |el| el.pl(zpx(merge::LINE_GUTTER)))
                    .when(column == Column::Review && frame.merge_enabled, |el| {
                        el.track_scroll(self.active_review_scroll())
                    })
                    .overflow_y_scroll()
                    .when(column == Column::Waiting, |list| {
                        list.children(lead.as_ref().map(|w| self.render_lead_card(w, cx)))
                    })
                    .map(|list| {
                        let queue_wrap = self.is_practice()
                            && matches!(column, Column::Review | Column::Waiting | Column::Merged)
                            && !rendered_cards.is_empty();
                        if queue_wrap {
                            let id = format!("queue-cards:{}", column.key());
                            list.pl_0().child(anchor(
                                id.clone(),
                                tracked(
                                    id,
                                    div()
                                        .relative()
                                        .flex_none()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .gap(zpx(10.0))
                                        .when(has_line, |el| el.pl(zpx(merge::LINE_GUTTER)))
                                        .children(rendered_cards),
                                ),
                                cx,
                            ))
                        } else {
                            list.children(rendered_cards)
                        }
                    })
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
                                    .font_family(fonts::mono().family)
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
                let list_wrap = div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(has_line, |el| el.ml(zpx(-merge::GUTTER_PULL)))
                    .child(list)
                    .children(review_bounds.map(
                        |(bounds_slot, hitbox_slot, drawn_scroll_y, review_scroll)| {
                            canvas(
                                move |bounds, window, _| {
                                    bounds_slot.set(Some(bounds));
                                    *hitbox_slot.borrow_mut() =
                                        Some(window.insert_hitbox(bounds, HitboxBehavior::Normal));
                                },
                                move |_, (), _, _| {
                                    let clamped = review_scroll
                                        .offset()
                                        .y
                                        .clamp(-review_scroll.max_offset().y, gpui::px(0.0));
                                    drawn_scroll_y.set(clamped);
                                },
                            )
                            .absolute()
                            .inset_0()
                        },
                    ));
                let col = div()
                    .relative()
                    .flex_1()
                    .min_w(zpx(COLUMN_MIN_WIDTH))
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list_wrap);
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
                    .filter(|w| Triage::for_workstream(frame, w) == group)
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
                            self.card(&placed, frame.column(w), frame, None, None, cx)
                                .into_any_element()
                        }))
                        .collect::<Vec<_>>()
                    })
                    .into_iter()
                    .flatten()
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
                    json!(
                        ws.iter()
                            .map(|p| p.view.item.id.clone())
                            .collect::<Vec<_>>()
                    ),
                )
            })
            .collect();
        let blank = frame.all.is_empty();
        let stopped_detail = frame.merge_lines.iter().find_map(|l| match &l.state {
            hyprlayer_models::MergeLineState::Stopped { detail, .. } => Some(detail.clone()),
            _ => None,
        });
        let stopped_approval = frame.merge_lines.iter().find_map(|l| match &l.state {
            hyprlayer_models::MergeLineState::Stopped { approval, .. } => {
                approval.as_ref().map(|a| a.0.clone())
            }
            _ => None,
        });
        let triage: serde_json::Map<String, Value> = Triage::ALL
            .into_iter()
            .map(|group| {
                let ids: Vec<String> = frame
                    .shown
                    .iter()
                    .filter(|w| Triage::for_workstream(&frame, w) == group)
                    .map(|w| w.item.id.clone())
                    .collect();
                (group.key().to_string(), json!(ids))
            })
            .collect();
        json!({
            "view": self.props.view,
            "branches": (!blank).then(|| frame.branches_line()).flatten(),
            "columns": columns,
            "triage": triage,
            "leadCard": self.lead_wait(project, &frame, cx).map(|w| json!({ "line": w.line(), "answer": w.answer() })),
            "blank": blank.then(|| self.blank_dump(project, cx)),
            "picker": self.picker_dump(project),
            "table": self.table_dump(project, &frame, cx),
            "tableDetail": self.table_detail_dump(project, &frame, cx),
            "mergeLine": {
                "enabled": frame.merge_enabled,
                "connected": frame.connected,
                "pending": self.pending_move.is_some(),
                "dragging": self.drag.dragged_id(),
                "hoveredSlot": self.drag.hovered_visual_index(),
                "refusedDrop": self.drag.is_refused(),
                "reviewScrollY": f32::from(self.active_review_scroll().offset().y),
                "stopDetail": stopped_detail,
                "stopApproval": stopped_approval,
                "detailPopover": self.detail_popover.as_ref().and_then(|p| {
                    merge::resolve_failure_detail(&frame, &p.workstream_id, now_ms()).map(|d| {
                        json!({
                            "workstreamId": d.workstream_id,
                            "title": d.title,
                            "stateLabel": d.state_label,
                            "hint": d.hint,
                            "hasResume": d.resume.is_some(),
                            "scrollY": f32::from(p.scroll.offset().y),
                            "maxScrollY": f32::from(p.scroll.max_offset().y),
                            "body": match &d.body {
                                merge::FailureBody::Output(s) => json!({ "kind": "output", "text": s }),
                                merge::FailureBody::Files(f) => json!({ "kind": "files", "files": f }),
                            },
                        })
                    })
                }),
                "inLine": frame.merge_lines.iter().flat_map(|l| l.in_line.iter().map(|e| e.workstream_id.clone())).collect::<Vec<_>>(),
            },
        })
    }
}

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let Some(project) = self.active_project() else {
            return div().into_any_element();
        };
        let frame = self.current_board_frame(&project, cx);
        if frame.all.is_empty() {
            self.drag = merge::BoardDrag::Idle;
            self.detail_popover = None;
            return self.render_blank(&project, window, cx);
        }
        let columns = frame.columns();
        let review_order = Self::review_ids_from(&columns);
        let order_changed = self.reconcile_drag(&frame, &review_order, true, window, cx);
        if order_changed && self.drag.is_active() {
            cx.on_next_frame(window, |this, _, cx| {
                if this.drag.is_active() {
                    cx.notify();
                }
            });
        }
        let detail_anchor = self
            .detail_popover
            .as_ref()
            .and_then(|p| self.detail_anchors.borrow().get(&p.workstream_id).copied());
        self.detail_anchors.borrow_mut().clear();
        let detail_overlay = match &mut self.detail_popover {
            Some(p) => match merge::resolve_failure_detail(&frame, &p.workstream_id, now_ms()) {
                Some(detail) => {
                    if !p.scrolled_initial
                        && matches!(&detail.body, merge::FailureBody::Output(s) if !s.trim().is_empty())
                    {
                        p.scroll.scroll_to_bottom();
                        p.scrolled_initial = true;
                    }
                    merge::render_detail_popover(
                        &detail,
                        p,
                        detail_anchor,
                        cx.weak_entity(),
                        window,
                        cx,
                    )
                }
                None => {
                    self.detail_popover = None;
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let t = tokens(cx);
        let name = self
            .project(&project, cx)
            .map(|p| p.mapped_name)
            .unwrap_or_default();
        let practice = self.is_practice();
        let view = if practice {
            BoardMode::Board
        } else {
            self.props.view
        };
        let option = |id: &'static str,
                      glyph: Key,
                      name: &'static str,
                      this: BoardMode,
                      cx: &mut Context<Self>| {
            tracked(
                id,
                segment(id, view == this, cx)
                    .tooltip(tip(name))
                    .on_click(cx.listener(move |board, _, _, cx| {
                        if board.props.view != this {
                            board.review_scroll = ScrollHandle::new();
                        }
                        board.props.view = this;
                        let _ = board.nav.update(cx, |n, _| {
                            n.state.board_view = this;
                            n.save();
                        });
                        cx.notify();
                    }))
                    .child(icon(glyph, Size::Sm)),
            )
        };
        let new_label = match frame.folder {
            true => button(
                "board-new",
                "New session",
                Variant::Primary,
                Ground::Panel,
                cx,
            ),
            false => with_icon(
                "board-new",
                Key::Branch,
                "New worktree",
                Variant::Primary,
                Ground::Panel,
                cx,
            ),
        };
        let header = div()
            .min_h(hyprlayer_ui::rows::header_height())
            .px(zpx(20.0))
            .py(zpx(4.0))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_x(zpx(14.0))
            .gap_y(zpx(4.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_basis(zpx(HEADING_BASIS))
                    .min_w_0()
                    .items_center()
                    .gap(zpx(10.0))
                    .child(self.render_project_picker(&project, name, window, cx))
                    .children(self.render_lead_chip(&project, cx)),
            )
            .children((view == BoardMode::Table).then(|| self.render_table_controls(cx)))
            .child(
                bordered(Ground::Panel, cx)
                    .child(option(
                        "board-view-triage",
                        Key::ViewTriage,
                        "Triage",
                        BoardMode::Triage,
                        cx,
                    ))
                    .child(option(
                        "board-view-board",
                        Key::ViewBoard,
                        "Board",
                        BoardMode::Board,
                        cx,
                    ))
                    .child(option(
                        "board-view-table",
                        Key::ViewTable,
                        "Table",
                        BoardMode::Table,
                        cx,
                    )),
            )
            .child(tracked(
                "board-new",
                new_label
                    .h_auto()
                    .py(zpx(5.0))
                    .px(zpx(13.0))
                    .gap(zpx(8.0))
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .on_click({
                        let nav = self.nav.clone();
                        move |e, window, cx| {
                            if e.click_count() > 1 {
                                return;
                            }
                            let _ = nav.update(cx, |n, cx| n.new_workstream(window, cx));
                        }
                    }),
            ));
        let header = if practice {
            practice::practice_header(self.nav.clone(), t, cx)
        } else {
            header
        };
        let body = match view {
            BoardMode::Board => self.render_columns(&project, &frame, columns, cx),
            BoardMode::Triage => self.render_triage(&frame, cx),
            BoardMode::Table => self.render_table(&project, &frame, cx),
        };
        if view != BoardMode::Table {
            self.table_tick = None;
        }
        let board_origin = self.geometry.board_origin.clone();
        let board_for_events = cx.weak_entity();
        let refused_cursor = self.drag.is_refused();
        let lifted = self
            .drag
            .active()
            .map(|drag| merge::render_lifted_card(drag, self.geometry.board_origin.get(), cx));
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .overflow_hidden()
            .capture_action(cx.listener(|this, _: &Dismiss, _, cx| {
                if this.drag.is_active() {
                    this.cancel_drag(cx);
                    cx.stop_propagation();
                } else if this.has_detail_popover()
                    && this
                        .nav
                        .upgrade()
                        .is_none_or(|n| n.update(cx, |n, cx| n.detail_popover_is_topmost(cx)))
                {
                    this.close_detail_popover(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                canvas(
                    move |bounds, _, _| board_origin.set(bounds.origin),
                    move |_, (), window, _| {
                        if refused_cursor {
                            window.set_window_cursor_style(CursorStyle::OperationNotAllowed);
                        }
                        let move_board = board_for_events.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = move_board.update(cx, |this, cx| {
                                    if !matches!(this.drag, merge::BoardDrag::Idle) {
                                        this.on_board_mouse_move(event, window, cx);
                                    }
                                });
                            }
                        });
                        let up_board = board_for_events.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                let _ = up_board.update(cx, |this, cx| {
                                    if !matches!(this.drag, merge::BoardDrag::Idle) {
                                        this.on_board_mouse_up(event, window, cx);
                                    }
                                });
                            }
                        });
                        let scroll_board = board_for_events.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ = scroll_board.update(cx, |this, cx| {
                                    if this.drag.is_active() {
                                        this.on_drag_scroll(event, cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().flex().flex_col().child(body)),
            )
            .children(frame.branches_line().filter(|_| !practice).map(|line| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(zpx(6.0))
                    .px(zpx(24.0))
                    .pb(zpx(12.0))
                    .typed(Type::Meta)
                    .font_family(fonts::mono().family)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Branch, Size::Xs))
                    .child(line)
            }))
            .children(
                lifted.map(|l| gpui::deferred(l).with_priority(hyprlayer_ui::popover::PAGE_LAYER)),
            )
            .children(detail_overlay)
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
            table_rows: self.state.table_rows,
            details_hidden: self.state.table_details_hidden,
            page_width: self.board_width().max(0.0).round() as u32,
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
        self.board.update(cx, |b, cx| {
            b.set_practice(None, cx);
            b.sync(board_props, cx);
        });
        let dock_props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| d.sync(dock_props, cx));
        let board = self.board.clone();
        let bypass_cache = Anchors::active(cx)
            || board.read(cx).picker_open()
            || board.read(cx).is_dragging()
            || board.read(cx).has_detail_popover()
            || board.read(cx).context_menu_open();
        let board_slot: Vec<AnyElement> = if bypass_cache {
            vec![
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(board)
                    .into_any_element(),
            ]
        } else {
            let renders = board.clone();
            self.board_carry
                .around(
                    AnyView::from(board),
                    StyleRefinement::default().flex_1().min_h_0().w_full(),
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

    pub(crate) fn render_practice_board(
        &mut self,
        practice: Entity<crate::features::tour::practice::PracticeBoard>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.board.update(cx, |b, cx| {
            b.set_practice(Some(practice), cx);
        });
        let board = self.board.clone();
        tracked(
            "board-page",
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(div().flex_1().min_h_0().w_full().child(board)),
        )
        .into_any_element()
    }

    pub fn board_dump(&self, cx: &App) -> Value {
        if self
            .tour
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|t| t.read(cx).practice_board().is_some())
        {
            return self.board.read(cx).dump(
                crate::features::tour::practice::PRACTICE_PROJECT,
                self,
                cx,
            );
        }
        let Some(project) = self.route.project_path() else {
            return Value::Null;
        };
        if self.route.item().is_some() {
            return Value::Null;
        }
        self.board.read(cx).dump(project, self, cx)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_card_menu(
    menu: PopupMenu,
    nav: &WeakEntity<Navigation>,
    board: &WeakEntity<BoardView>,
    id: &str,
    title: &str,
    attached_pr: Option<u32>,
    merge_pr: Option<u32>,
    project_path: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> (PopupMenu, Option<card::JoinPreviewQuery>) {
    let Some(board_entity) = board.upgrade() else {
        return (menu, None);
    };
    if let Some((practice, _)) = board_entity.read(cx).practice.as_ref() {
        let practice = practice.clone();
        let menu = practice::build_practice_card_menu(
            menu,
            &practice,
            board,
            id,
            title,
            merge_pr,
            project_path,
            window,
            cx,
        );
        return (menu, None);
    }
    let Some(nav) = nav.upgrade() else {
        return (menu, None);
    };
    let menu = pr_items(sized_menu(menu, window), &nav, id, attached_pr, true);
    let menu = match nav.read(cx).carried_plan(id) {
        Some(path) => {
            let target = plan_goal_target(nav.read(cx), id, &path, cx);
            let (nav, id) = (nav.clone(), id.to_string());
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
    };
    let needs_preview = {
        let b = board_entity.read(cx);
        let ml = b.services.merge_lines.read(cx);
        ml.enabled(cx)
            && ml.connected(cx)
            && merge_pr.is_some()
            && find_entry(ml.lines_for(project_path, cx), id).is_none_or(|m| !m.in_line)
    };
    if needs_preview {
        board_entity.update(cx, |b, cx| b.want_join_preview(project_path, id, cx));
    }
    let (ctx, pending_preview) = {
        let b = board_entity.read(cx);
        let ml = b.services.merge_lines.read(cx);
        if !ml.enabled(cx) || !ml.connected(cx) {
            (None, None)
        } else {
            let lines = ml.lines_for(project_path, cx);
            let workstreams = b.services.project_workstreams(project_path, cx);
            let mut titles: HashMap<String, String> = workstreams
                .iter()
                .map(|ws| (ws.item.id.clone(), ws.item.title.clone()))
                .collect();
            for line in lines {
                for entry in line.in_line.iter().chain(&line.out) {
                    titles
                        .entry(entry.workstream_id.clone())
                        .or_insert_with(|| entry.title.clone());
                }
            }
            let preview = b.join_preview_for(id, cx);
            let base_pr = preview.as_ref().and_then(|p| {
                workstreams
                    .iter()
                    .find(|ws| ws.item.id != id && ws.item.branch == p.target)
                    .and_then(pr_number)
            });
            let pending = (needs_preview && preview.is_none())
                .then(|| b.preview_query(id))
                .flatten();
            (
                Some(merge::MenuContext::from_board(
                    id,
                    title,
                    merge_pr.unwrap_or(0),
                    project_path,
                    lines,
                    preview,
                    base_pr,
                    titles,
                )),
                pending,
            )
        }
    };
    let menu = match ctx {
        Some(ctx) => merge::append_merge_menu_items(menu, ctx, board.clone(), window, cx),
        None => menu,
    };
    (menu, pending_preview)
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
        from_tab: None,
    }))
    .tab()
}
