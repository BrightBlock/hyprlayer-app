//! The project page's board (`ProjectPipeline`): the pipeline columns, triage and table views.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{
    canvas, div, AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_client::error::AppError;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_core::CoreError;
use hyprlayer_models::workstream::PrState;
use hyprlayer_models::{GoalSource, SessionState, Stage, WorkstreamStatus, WorktreeMode};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use hyprlayer_ui::button::{button, with_icon, Variant};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{bordered, segment};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{menu_item, sized_menu, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::UiError;
use crate::features::dashboard::fleet;
use crate::features::dashboard::model::compact_age;
use crate::features::goals::{GoalRequest, StartRequest, Target};
use crate::features::projects::{git_chip, pr_items};
use crate::features::review::Review;
use crate::features::session::live;
use crate::features::settings::ui;
use crate::format::now_ms;
use crate::navigation::Navigation;
use crate::state::BoardView;
use crate::tabs::tree::SESSION;

mod blank;
mod card;
mod picker;

pub use card::Cards;
use card::{board_columns, merged_card, waited_chip, Placed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Column {
    Planning,
    Implementing,
    Waiting,
    Review,
    Merged,
}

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

/// `pipelineColumnOf`: a live question, then the PR, then the stage; a closed PR didn't ship.
pub fn column_of(view: &WorkstreamView, waiting: bool) -> Column {
    if waiting {
        return Column::Waiting;
    }
    match view.item.observed_pr.map(|p| p.state) {
        Some(PrState::Merged) => return Column::Merged,
        Some(PrState::Closed) => return Column::Implementing,
        Some(PrState::Open) => return Column::Review,
        None if view.item.pr_number.is_some() => return Column::Review,
        None => {}
    }
    match view.item.stage {
        Stage::Implement => Column::Implementing,
        Stage::Validate | Stage::Commit | Stage::Ship | Stage::Revise => Column::Review,
        // Untracked files don't count: a worktree's .envrc and thoughts/ would mark every one as started.
        Stage::General if view.git.dirty > 0 || view.git.base.ahead > 0 => Column::Implementing,
        _ => Column::Planning,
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

impl Navigation {
    fn board_frame(&self, project: &str, cx: &App) -> BoardFrame {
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
        let open = crate::features::dashboard::picks(self, cx);
        let ptys = crate::features::dashboard::ptys(self, cx);
        let registry = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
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

    pub(crate) fn project_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        let mut list: Vec<WorkstreamView> = self
            .workstreams
            .read(cx)
            .last()
            .map(|l| {
                l.iter()
                    .filter(|w| {
                        w.item.project_path == project && w.item.status == WorkstreamStatus::Active
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        list.sort_by(|a, b| b.item.updated_at.total_cmp(&a.item.updated_at));
        list
    }

    /// `leadCard`: the Lead waits on you, about nothing the board shows.
    fn lead_wait(&self, project: &str, frame: &BoardFrame, cx: &App) -> Option<LeadWait> {
        let lead = self.lead_for(project, cx)?;
        let (workstream, session) = (lead.workstream_id?, lead.session_id?);
        let listed = frame.all.iter().any(|w| w.item.id == workstream);
        let waiting = (self.sessions.read(cx).last()?.iter()).any(|a| {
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
                .on_click(cx.listener(move |this, _, _, cx| this.open_card(&id, cx)))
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
    fn card_live(&self, view: &WorkstreamView, cx: &App) -> Option<Live> {
        let open = crate::features::dashboard::picks(self, cx);
        let ptys = crate::features::dashboard::ptys(self, cx);
        let registry = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
        let fleet = fleet::fold(std::slice::from_ref(view), &open, ptys, registry);
        let item = fleet.live.into_iter().next()?;
        Some(Live {
            activity: item.activity,
            session: item.session_id,
            line: item.line,
        })
    }

    /// `openSession`: a tab only for the fleet's live session, so an idle card opens none.
    fn open_card(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open_workstream(id, cx);
        let session = (self.workstream(id, cx))
            .and_then(|view| self.card_live(&view, cx))
            .and_then(|live| live.session);
        if let Some(session) = session {
            self.select_session_tab(id, &session, Stage::General, cx);
        }
    }

    /// Attach or Change PR…, Detach PR #N, and Run until met… for a workstream carrying a plan.
    fn card_menu(
        &self,
        w: &WorkstreamView,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut gpui::Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let nav = cx.entity();
        let (id, pr) = (w.item.id.clone(), w.item.pr_number);
        move |menu, window, cx| {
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

    /// The workstream's open session tabs, by session id.
    fn session_tabs<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a str> {
        self.state
            .tabs
            .get(id)
            .into_iter()
            .flat_map(|ws| ws.tabs.iter())
            .filter(|tab| tab.spec.kind == SESSION)
            .filter_map(|tab| tab.spec.key.as_deref())
    }

    /// Reads the plan each of `id`'s session tabs builds, for `plan_goal_target`.
    fn want_plan_keys(&self, id: &str, cx: &mut Context<Self>) {
        let Some(keys) = cx.try_global::<Review>().map(|r| r.keys.clone()) else {
            return;
        };
        keys.update(cx, |k, cx| {
            self.session_tabs(id).for_each(|s| k.want(s, cx))
        });
    }

    /// `usePlanPath`: the first plan doc one of the workstream's tabs carries.
    pub(crate) fn carried_plan(&self, id: &str) -> Option<String> {
        (self.state.tabs.get(id)?.tabs.iter())
            .flat_map(|tab| &tab.spec.docs)
            .find(|doc| doc.role == "plan")
            .map(|doc| doc.path.clone())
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
        let t = tokens(cx);
        let name = self
            .project(project, cx)
            .map(|p| p.mapped_name)
            .unwrap_or_default();
        let view = self.state.board_view;
        let option =
            |id: &'static str, label: &'static str, this: BoardView, cx: &mut Context<Self>| {
                tracked(
                    id,
                    segment(id, view == this, cx)
                        .on_click(cx.listener(move |nav, _, _, cx| {
                            nav.state.board_view = this;
                            nav.save();
                            cx.notify();
                        }))
                        .child(label),
                )
            };
        let frame = self.board_frame(project, cx);
        if frame.all.is_empty() {
            return self.render_blank(project, window, cx);
        }
        self.want_card_reads(project, &frame, cx);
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
                    .child(self.render_project_picker(project, name, window, cx))
                    .children(self.render_lead_chip(project, cx)),
            )
            .child(
                bordered(cx)
                    .child(option("board-view-triage", "Triage", BoardView::Triage, cx))
                    .child(option("board-view-board", "Board", BoardView::Board, cx))
                    .child(option("board-view-table", "Table", BoardView::Table, cx)),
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
                    .on_click(cx.listener(|this, _, window, cx| this.new_workstream(window, cx))),
            ));
        let body = match view {
            BoardView::Board => self.render_columns(project, &frame, cx),
            BoardView::Triage => self.render_triage(&frame, cx),
            BoardView::Table => self.render_table(&frame, cx),
        };
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| d.sync(props, cx));
        let board_height = self.lead_dock.read(cx).board_height();
        let dock = self.lead_dock.clone();
        let overlay = self.lead_overlay.clone();
        tracked(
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
                .child(dock)
                .child(overlay),
        )
        .into_any_element()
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
        let mut row = div()
            .id("board")
            .flex_1()
            .min_h_0()
            .flex()
            .gap(zpx(14.0))
            .px(zpx(24.0))
            .pt(zpx(12.0))
            .pb(zpx(20.0))
            .overflow_x_scroll();
        for column in Column::ALL {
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
            let mut list = div()
                .id(SharedString::from(format!("column-list:{}", column.key())))
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .overflow_y_scroll();
            if column == Column::Waiting {
                list = list.children(lead.as_ref().map(|w| self.render_lead_card(w, cx)));
            }
            list = list.children(cards.iter().map(|placed| {
                let ask = ask.filter(|a| a.subject == placed.view.item.id);
                self.card(placed, column, frame, ask, cx)
            }));
            if column == Column::Merged {
                list = list.children(merged.iter().take(MERGED_VISIBLE).map(|a| {
                    let key = format!("merged:{}", a.item.id);
                    tracked(
                        key.clone(),
                        merged_card(&a.item.title, &a.item.branch, cx)
                            .id(SharedString::from(key))
                            .relative()
                            .cursor_pointer()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_archive(window, cx)),
                            ),
                    )
                }));
                if merged.len() > MERGED_VISIBLE {
                    let more = format!("+{} more today", merged.len() - MERGED_VISIBLE);
                    let ink = t.ink;
                    list = list.child(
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
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_archive(window, cx)),
                            )
                            .child(more),
                    );
                }
            }
            let col = div()
                .relative()
                .flex_1()
                .min_w(zpx(200.0))
                .flex()
                .flex_col()
                .child(header)
                .child(list);
            row = row.child(tracked(format!("column:{}", column.key()), col));
        }
        row.into_any_element()
    }

    fn render_triage(&mut self, frame: &BoardFrame, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let mut body = div()
            .id("triage")
            .flex_1()
            .overflow_y_scroll()
            .p(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(12.0));
        for group in Triage::ALL {
            let members: Vec<&WorkstreamView> = frame
                .shown
                .iter()
                .filter(|w| Triage::of(frame.live_of(&w.item.id).map(|live| live.activity)) == group)
                .collect();
            if members.is_empty() {
                continue;
            }
            body = body.child(
                div()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child(group.label()),
            );
            body = body.children(members.into_iter().map(|w| {
                let placed = Placed {
                    view: w.clone(),
                    parent_title: None,
                    children: Vec::new(),
                };
                self.card(&placed, frame.column(w), frame, None, cx)
            }));
        }
        body.into_any_element()
    }

    fn render_table(&mut self, frame: &BoardFrame, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let cell = |w: f32, text: String| div().w(zpx(w)).flex_none().truncate().child(text);
        let mut body = div()
            .id("table")
            .flex_1()
            .overflow_y_scroll()
            .p(zpx(16.0))
            .flex()
            .flex_col();
        body = body.child(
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
        );
        for w in &frame.shown {
            let id = w.item.id.clone();
            let column = column_of(w, frame.needs_you(&id));
            let key = format!("card:{id}");
            body = body.child(tracked(
                key.clone(),
                hyprlayer_ui::rows::row(
                    SharedString::from(key),
                    hyprlayer_ui::rows::Tier::Standard,
                    cx,
                )
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .on_click(cx.listener(move |this, _, _, cx| this.open_card(&id, cx)))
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
            ));
        }
        body.into_any_element()
    }

    pub fn board_dump(&self, cx: &App) -> Value {
        let Some(project) = self.route.project_path() else {
            return Value::Null;
        };
        if self.route.item().is_some() {
            return Value::Null;
        }
        let frame = self.board_frame(project, cx);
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
            "view": self.state.board_view,
            "branches": (!blank).then(|| frame.branches_line()).flatten(),
            "columns": columns,
            "leadCard": self.lead_wait(project, &frame, cx).map(|w| json!({ "line": w.line(), "answer": w.answer() })),
            "blank": blank.then(|| self.blank_dump(project, cx)),
            "picker": self.picker_dump(project),
        })
    }
}

/// `PageError` with `project_not_found`: a route to a project the server no longer maps.
fn not_found(project: &str, cx: &App) -> AnyElement {
    let error = UiError::from(AppError::from(CoreError::ProjectNotFound {
        path: project.to_string(),
    }));
    div()
        .p(zpx(32.0))
        .child(ui::error_note("page-error", &error, None, cx))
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
