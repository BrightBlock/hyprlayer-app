//! The project page's board (`ProjectPipeline`): the pipeline columns, triage and table views.

use std::collections::BTreeMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use hyprlayer_client::error::AppError;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_core::CoreError;
use hyprlayer_models::workstream::PrState;
use hyprlayer_models::{
    GoalSource, ProjectSource, SessionState, Stage, WorkstreamStatus, WorktreeMode,
};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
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
mod picker;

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

/// Its parent links loop back to it, so no ancestor can host its card.
fn in_cycle(w: &WorkstreamView, list: &[WorkstreamView]) -> bool {
    let mut seen = vec![w.item.id.as_str()];
    let mut next = w.item.parent_workstream_id.as_deref();
    while let Some(id) = next {
        if seen.contains(&id) {
            return true;
        }
        seen.push(id);
        next = list
            .iter()
            .find(|o| o.item.id == id)
            .and_then(|o| o.item.parent_workstream_id.as_deref());
    }
    false
}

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

    fn of(sessions: &[&ActiveSession]) -> Self {
        sessions
            .iter()
            .map(|a| match a.session.state {
                SessionState::AwaitingPermission | SessionState::AwaitingQuestion => Self::NeedsYou,
                SessionState::SpawnFailed | SessionState::Crashed => Self::Failed,
                _ if a.session.working => Self::Running,
                SessionState::Running | SessionState::Starting => Self::Finished,
                _ => Self::Idle,
            })
            .min()
            .unwrap_or(Self::Idle)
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
    /// `ProjectPipeline`'s footer: worktree branches only, and none for a folder project.
    fn branches_line(&self, project: &str, cx: &App) -> Option<String> {
        let folder = self
            .project(project, cx)
            .is_some_and(|p| p.source == ProjectSource::Folder);
        let branches = self
            .project_workstreams(project, cx)
            .iter()
            .filter(|w| w.item.worktree_mode != WorktreeMode::Folder)
            .count();
        let noun = if branches == 1 { "branch" } else { "branches" };
        (!folder).then(|| format!("{branches} {noun} active"))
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

    /// `ProjectPipeline`'s `mainId`: the Lead's own workstream, once the Lead has a session.
    fn lead_main(&self, project: &str, cx: &App) -> Option<String> {
        let lead = self.lead_for(project, cx)?;
        lead.session_id.and(lead.workstream_id)
    }

    /// `ProjectPipeline`'s `shown`: the board's workstreams, without the Lead's own.
    fn board_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        let main = self.lead_main(project, cx);
        (self.project_workstreams(project, cx).into_iter())
            .filter(|w| Some(&w.item.id) != main.as_ref())
            .collect()
    }

    /// `leadCard`: the Lead waits on you, about nothing the board shows.
    fn lead_wait(&self, project: &str, cx: &App) -> Option<LeadWait> {
        let lead = self.lead_for(project, cx)?;
        let (workstream, session) = (lead.workstream_id?, lead.session_id?);
        let listed =
            (self.project_workstreams(project, cx).iter()).any(|w| w.item.id == workstream);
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
        let shown = self.board_workstreams(project, cx);
        let subject = (pending.and_then(|q| q.subject.as_ref()))
            .is_some_and(|s| shown.iter().any(|w| w.item.id == s.workstream_id));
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
                        .child(
                            div()
                                .px(zpx(6.0))
                                .py(zpx(2.0))
                                .rounded(zpx(3.0))
                                .bg(t.warn.opacity(0.18))
                                .font_family(fonts::MONO)
                                .typed(Type::Meta)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.tints.q_label)
                                .child(waited),
                        )
                        .child(answer),
                ),
        )
        .into_any_element()
    }

    /// Cards by column; a child folds under its parent when both sit in one column.
    fn columns(&self, project: &str, cx: &App) -> BTreeMap<Column, Vec<WorkstreamView>> {
        let list = self.board_workstreams(project, cx);
        let col = |w: &WorkstreamView| column_of(w, self.needs_you(w, cx));
        let mut out: BTreeMap<Column, Vec<WorkstreamView>> =
            Column::ALL.iter().map(|c| (*c, Vec::new())).collect();
        for w in &list {
            let parent = w
                .item
                .parent_workstream_id
                .as_ref()
                .filter(|p| **p != w.item.id && !in_cycle(w, &list))
                .and_then(|p| list.iter().find(|o| &o.item.id == p));
            if parent.is_some_and(|p| col(p) == col(w)) {
                continue;
            }
            out.entry(col(w)).or_default().push(w.clone());
        }
        out
    }

    /// `ProjectPipeline`'s `live` for one card: its most urgent agent, PTY agents included, and
    /// the session to open, which a PTY's activity leaves unset.
    fn card_live(
        &self,
        view: &WorkstreamView,
        cx: &App,
    ) -> Option<(fleet::Activity, Option<String>)> {
        let open = crate::features::dashboard::picks(self, cx);
        let ptys = crate::features::dashboard::ptys(self, cx);
        let registry = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
        let fleet = fleet::fold(std::slice::from_ref(view), &open, ptys, registry);
        let item = fleet.live.into_iter().next()?;
        Some((item.activity, item.session_id))
    }

    /// `PipelineBoard`'s Waiting: the card's most urgent agent waits on the user.
    fn needs_you(&self, view: &WorkstreamView, cx: &App) -> bool {
        self.card_live(view, cx)
            .is_some_and(|(activity, _)| activity == fleet::Activity::NeedsYou)
    }

    /// `openSession`: a tab only for the fleet's live session, so an idle card opens none.
    fn open_card(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open_workstream(id, cx);
        let session = (self.workstream(id, cx))
            .and_then(|view| self.card_live(&view, cx))
            .and_then(|(_, session)| session);
        if let Some(session) = session {
            self.select_session_tab(id, &session, Stage::General, cx);
        }
    }

    fn card(
        &self,
        w: &WorkstreamView,
        column: Column,
        title_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = w.item.id.clone();
        let key = format!("card:{id}");
        let archiving = self.archiving.contains(&id);
        let children = self
            .project_workstreams(&w.item.project_path, cx)
            .into_iter()
            .filter(|c| c.item.parent_workstream_id.as_deref() == Some(id.as_str()))
            .count();
        // `prNumberOf`: a closed PR's number gives way to the attached one.
        let pr = w
            .item
            .observed_pr
            .filter(|p| p.state != PrState::Closed)
            .map(|p| p.number)
            .or(w.item.pr_number);
        let card = tracked(
            key.clone(),
            div()
                .id(SharedString::from(key))
                .relative()
                .p(zpx(10.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .when(archiving, |el| el.opacity(0.5))
                .on_click(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.open_card(&id, cx)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .child(if archiving {
                            Navigation::archiving_mark(format!("card-archiving:{id}"), &t)
                        } else {
                            div()
                                .size(zpx(6.0))
                                .rounded_full()
                                .bg(column.dot(t))
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(title_weight)
                                .text_color(t.ink)
                                .child(w.item.title.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(zpx(6.0))
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(div().min_w_0().truncate().child(w.item.branch.clone()))
                        .children(git_chip(w))
                        .children(pr.map(|n| format!("#{n}")))
                        .when(children > 0, |el| el.child(format!("+{children}"))),
                ),
        );
        // `ProjectPage`'s `onCardContextMenu`: a folder project's cards have no menu.
        let folder = self
            .project(&w.item.project_path, cx)
            .is_some_and(|p| p.source == ProjectSource::Folder);
        if folder {
            card.into_any_element()
        } else {
            let id = w.item.id.clone();
            // Read on the click that opens the menu, so painting the board reads no session.
            let ask = cx.listener(move |this: &mut Self, _, _, cx| {
                if this.carried_plan(&id).is_some() {
                    this.want_plan_keys(&id, cx);
                }
            });
            card.on_mouse_down(MouseButton::Right, ask)
                .context_menu(self.card_menu(w, cx))
                .into_any_element()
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
                    let (nav, id) = (nav.clone(), id.clone());
                    menu.item(menu_item("menu:run-until-met", "Run until met…").on_click(
                        move |_, _, cx| {
                            nav.update(cx, |n, cx| {
                                let target = plan_goal_target(n, &id, &path, cx);
                                n.open_tab(&id, run_until_met(&path, target), cx);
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
    fn carried_plan(&self, id: &str) -> Option<String> {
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
            .projects
            .read(cx)
            .last()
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
        let segment =
            |id: &'static str, label: &'static str, this: BoardView, cx: &mut Context<Self>| {
                let on = view == this;
                tracked(
                    id,
                    div()
                        .id(id)
                        .relative()
                        .h(zpx(24.0))
                        .px(zpx(8.0))
                        .flex()
                        .items_center()
                        .rounded(zpx(3.0))
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .font_weight(if on {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if on { t.ink } else { t.ink_dim })
                        .when(on, |el| el.bg(t.panel_2))
                        .on_click(cx.listener(move |nav, _, _, cx| {
                            nav.state.board_view = this;
                            nav.save();
                            cx.notify();
                        }))
                        .child(label),
                )
            };
        if self.project_workstreams(project, cx).is_empty() {
            return self.render_blank(project, window, cx);
        }
        let header = div()
            .h(zpx(48.0))
            .px(zpx(16.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(10.0))
            .border_b_1()
            .border_color(t.edge)
            .child(self.render_project_picker(project, name, window, cx))
            .children(self.render_lead_chip(project, cx))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .gap(zpx(2.0))
                    .p(zpx(2.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .child(segment(
                        "board-view-triage",
                        "Triage",
                        BoardView::Triage,
                        cx,
                    ))
                    .child(segment("board-view-board", "Board", BoardView::Board, cx))
                    .child(segment("board-view-table", "Table", BoardView::Table, cx)),
            )
            .child(tracked(
                "board-new",
                button("board-new", "New worktree", Variant::Primary, cx)
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .on_click(cx.listener(|this, _, window, cx| this.new_workstream(window, cx))),
            ));
        let body = match view {
            BoardView::Board => self.render_columns(project, cx),
            BoardView::Triage => self.render_triage(project, cx),
            BoardView::Table => self.render_table(project, cx),
        };
        let dock = self.render_lead_dock(project, window, cx);
        let overlay = self.render_lead_overlay(project, window, cx);
        tracked(
            "board-page",
            div()
                .relative()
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
                .children(self.branches_line(project, cx).map(|line| {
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
                .children(dock)
                .children(overlay),
        )
        .into_any_element()
    }

    /// `PipelineBoard`: columns share the width, 200 at least, and the row scrolls past that.
    fn render_columns(&mut self, project: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let columns = self.columns(project, cx);
        let merged = self
            .archived
            .read(cx)
            .last()
            .map(|a| merged_today(a, project))
            .unwrap_or_default();
        let lead = self.lead_wait(project, cx);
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
            let cards = columns.get(&column).cloned().unwrap_or_default();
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
            for w in &cards {
                list = list.child(self.card(w, column, FontWeight::SEMIBOLD, cx));
            }
            if column == Column::Merged {
                for a in merged.iter().take(MERGED_VISIBLE) {
                    list = list.child(
                        div()
                            .p(zpx(10.0))
                            .rounded(zpx(5.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink_dim)
                            .child(a.item.title.clone()),
                    );
                }
                if merged.len() > MERGED_VISIBLE {
                    list = list.child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(format!("+{} more today", merged.len() - MERGED_VISIBLE)),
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

    fn render_triage(&mut self, project: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let list = self.board_workstreams(project, cx);
        let sessions = self.sessions.read(cx).last().cloned().unwrap_or_default();
        let mut body = div()
            .id("triage")
            .flex_1()
            .overflow_y_scroll()
            .p(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(12.0));
        for group in Triage::ALL {
            let members: Vec<&WorkstreamView> = list
                .iter()
                .filter(|w| {
                    let mine: Vec<&ActiveSession> = sessions
                        .iter()
                        .filter(|a| a.workstream.id == w.item.id)
                        .collect();
                    Triage::of(&mine) == group
                })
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
            for w in members {
                let column = column_of(w, self.needs_you(w, cx));
                body = body.child(self.card(w, column, FontWeight::MEDIUM, cx));
            }
        }
        body.into_any_element()
    }

    fn render_table(&mut self, project: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let list = self.board_workstreams(project, cx);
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
        for w in list {
            let id = w.item.id.clone();
            let column = column_of(&w, self.needs_you(&w, cx));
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
                .child(cell(90.0, git_chip(&w).unwrap_or_default()).typed(Type::Meta))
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
        let columns: serde_json::Map<String, Value> = self
            .columns(project, cx)
            .into_iter()
            .map(|(c, ws)| {
                (
                    c.key().to_string(),
                    json!(ws.iter().map(|w| w.item.id.clone()).collect::<Vec<_>>()),
                )
            })
            .collect();
        let blank = self.project_workstreams(project, cx).is_empty();
        json!({
            "view": self.state.board_view,
            "branches": (!blank).then(|| self.branches_line(project, cx)).flatten(),
            "columns": columns,
            "leadCard": self.lead_wait(project, cx).map(|w| json!({ "line": w.line(), "answer": w.answer() })),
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
