//! `PipelineCard`: a workstream on the board, its sub-workstreams folded under it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, canvas, div, relative,
};
use gpui_component::menu::ContextMenuExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::pr::{ChecksState, PrState as LookupState, PrStatus, ReviewDecision};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::workstream::PrState;
use hyprlayer_models::{Harness, MergeJoinPreview, ProjectSource, SessionState, WorktreeMode};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dot;
use hyprlayer_ui::elevation;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::rows::{Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::merge;
use super::{BoardFrame, BoardView, Column, Live};
use crate::events::{self, Topic};
use crate::features::agents::model::model_display_name;
use crate::features::dashboard::{fleet, model::compact_age};
use crate::features::projects::activity_fill;
use crate::features::review::flow::{PrQuery, known_pr, pr_query};
use crate::features::session::live;
use crate::features::session_extras::sessions::stage_label;
use crate::format::{compact_count, now_ms};
use crate::navigation::Navigation;
use crate::plan_doc;
use crate::query::{Query, fetch};
use crate::state::merge_line::{
    EntryMatch, LineSegment, can_drag_card, entry_needs_ok, merge_foot, rpc_preview_join,
};

type PlanProgress = (u64, usize, Option<(usize, usize)>);
pub(super) type JoinPreviewQuery = Entity<Query<String, Option<MergeJoinPreview>>>;

/// What the cards read beyond the lists the shell holds, and which folds are open.
#[derive(Default)]
pub struct Cards {
    project: Option<String>,
    prs: HashMap<String, (PrQuery, Subscription, Subscription)>,
    previews: HashMap<String, (JoinPreviewQuery, Subscription)>,
    plans: HashMap<String, (Entity<Query<String, Document>>, Subscription)>,
    plan_progress: RefCell<HashMap<String, PlanProgress>>,
    open_folds: HashSet<String>,
}

impl Cards {
    pub fn set_project(&mut self, project: Option<&str>) {
        if self.project.as_deref() != project {
            self.prs.clear();
            self.previews.clear();
            self.plans.clear();
            self.plan_progress.borrow_mut().clear();
            self.project = project.map(str::to_string);
        }
    }

    pub fn retain_workstreams(&mut self, live: &HashSet<String>, live_plans: &HashSet<String>) {
        self.prs.retain(|id, _| live.contains(id));
        self.previews.retain(|id, _| live.contains(id));
        self.plans.retain(|path, _| live_plans.contains(path));
        self.plan_progress
            .borrow_mut()
            .retain(|path, _| live_plans.contains(path));
        self.open_folds.retain(|id| live.contains(id));
    }

    fn cached_progress(&self, path: &str, mtime_ms: f64, content: &str) -> Option<(usize, usize)> {
        let key = (mtime_ms.to_bits(), content.len());
        if let Some(&(cached_mtime, cached_len, cached)) = self.plan_progress.borrow().get(path)
            && (cached_mtime, cached_len) == key
        {
            return cached;
        }
        let parsed = progress(content, path);
        self.plan_progress
            .borrow_mut()
            .insert(path.to_string(), (key.0, key.1, parsed));
        parsed
    }
}

/// A card and the sub-workstreams folded under it.
pub struct Placed {
    pub view: WorkstreamView,
    pub parent_title: Option<String>,
    pub children: Vec<(WorkstreamView, Column)>,
}

/// `boardColumns`: a child folds under its nearest ancestor that has a card, and keeps a card of
/// its own when it sits in another column than its parent or `keep` says so.
pub fn board_columns(
    views: &[WorkstreamView],
    column: impl Fn(&WorkstreamView) -> Column,
    keep: impl Fn(&WorkstreamView) -> bool,
) -> BTreeMap<Column, Vec<Placed>> {
    let parent = |v: &WorkstreamView| {
        v.item
            .parent_workstream_id
            .as_deref()
            .filter(|p| *p != v.item.id)
            .and_then(|p| views.iter().find(|o| o.item.id == p))
    };
    let alone = |v: &WorkstreamView| keep(v) || parent(v).is_none_or(|p| column(p) != column(v));
    let host = |v: &WorkstreamView| {
        let mut seen = HashSet::from([v.item.id.as_str()]);
        std::iter::successors(parent(v), |p| parent(p))
            .take_while(|p| seen.insert(p.item.id.as_str()))
            .find(|p| alone(p))
            .map(|p| p.item.id.clone())
    };
    let hosts: Vec<(&WorkstreamView, Option<String>)> =
        views.iter().map(|v| (v, host(v))).collect();
    let children = |id: &str| {
        hosts
            .iter()
            .filter(|(_, h)| h.as_deref() == Some(id))
            .map(|(v, _)| ((*v).clone(), column(v)))
            .collect()
    };
    let empty = Column::ALL.map(|c| (c, Vec::new())).into_iter().collect();
    hosts.iter().filter(|(v, h)| h.is_none() || alone(v)).fold(
        empty,
        |mut out: BTreeMap<Column, Vec<Placed>>, (v, h)| {
            out.entry(column(v)).or_default().push(Placed {
                view: (*v).clone(),
                parent_title: h
                    .as_ref()
                    .and_then(|_| parent(v))
                    .map(|p| p.item.title.clone()),
                children: children(&v.item.id),
            });
            out
        },
    )
}

/// `workstreamPlace`.
pub fn place(view: &WorkstreamView) -> String {
    match view.item.worktree_mode {
        WorktreeMode::Folder => "folder".into(),
        _ if detached(view) => "detached HEAD".into(),
        _ => short_branch(view.git.branch.as_deref().unwrap_or(&view.item.branch)).into(),
    }
}

fn detached(view: &WorkstreamView) -> bool {
    view.item.worktree_mode != WorktreeMode::Folder && view.git.exists && view.git.branch.is_none()
}

fn short_branch(name: &str) -> &str {
    name.trim_prefix("origin/")
}

fn off_base(view: &WorkstreamView) -> bool {
    !view.item.branch.is_empty() && view.item.branch != short_branch(&view.item.base_branch)
}

fn harness_short(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "Claude",
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Antigravity => "Antigravity",
    }
}

/// `prNumberOf`: a closed PR's number gives way to the attached one.
pub fn pr_number(view: &WorkstreamView) -> Option<u32> {
    view.item
        .observed_pr
        .filter(|p| p.state != PrState::Closed)
        .map(|p| p.number)
        .or(view.item.pr_number)
}

/// `usePrSummary`.
fn pr_summary(number: u32, status: Option<&PrStatus>) -> String {
    let Some(status) = status else {
        return format!("PR #{number}");
    };
    let checks = match status.checks.state {
        ChecksState::Passing => Some("checks ✓".to_string()),
        ChecksState::Failing => Some(format!("{} failing", status.checks.failed)),
        ChecksState::Pending => Some("checks running".to_string()),
        ChecksState::None => None,
    };
    let review = match status.review_decision {
        Some(ReviewDecision::Approved) => Some("approved"),
        Some(ReviewDecision::ChangesRequested) => Some("changes requested"),
        _ => None,
    };
    [
        Some(format!("PR #{}", status.number)),
        checks,
        review.map(str::to_string),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// `usePlanProgress`: the plan's checked boxes over all of them.
fn progress(content: &str, path: &str) -> Option<(usize, usize)> {
    let doc = plan_doc::parse(content, path);
    let rows = || doc.phases.iter().flat_map(|p| p.rows.iter());
    let total = rows().count();
    (total > 0).then(|| (rows().filter(|r| r.checked).count(), total))
}

/// The newest session the registry lists for the workstream.
fn newest<'a>(sessions: &'a [ActiveSession], id: &str) -> Option<&'a ActiveSession> {
    sessions
        .iter()
        .filter(|a| a.session.workstream_id == id)
        .max_by(|a, b| {
            a.session
                .started_at
                .partial_cmp(&b.session.started_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// The Lead's open question about a workstream the board shows.
pub struct Ask {
    pub subject: String,
    pub question: Option<String>,
    pub since: Option<f64>,
}

struct CardState<'a> {
    workstream: &'a WorkstreamView,
    column: Column,
    live: Option<&'a Live>,
    ask: Option<&'a Ask>,
    waiting: bool,
    driven: bool,
    merge_entry: Option<EntryMatch<'a>>,
}

impl BoardView {
    /// `useLeadAsk` against an already-computed project board slice.
    pub(super) fn lead_ask_in(
        &self,
        lead: Option<&hyprlayer_models::LeadView>,
        shown: &[WorkstreamView],
        cx: &App,
    ) -> Option<Ask> {
        let lead = lead?;
        let model = live::get(lead.session_id.as_deref()?, cx)?;
        let entry = model.read(cx).entry()?;
        let waiting = (self.services.sessions.read(cx).last()?.iter()).any(|a| {
            a.session.id == entry.id
                && matches!(
                    a.session.state,
                    SessionState::AwaitingPermission | SessionState::AwaitingQuestion
                )
        });
        let pending = entry.view.pending_question.as_ref()?;
        let subject = pending.subject.as_ref()?.workstream_id.clone();
        (waiting && shown.iter().any(|w| w.item.id == subject)).then(|| Ask {
            subject,
            question: pending.questions.first().map(|q| q.question.clone()),
            since: entry.awaiting_since,
        })
    }

    /// Reads each Review card's PR and each Implementing card's plan, once per board.
    pub(super) fn want_card_reads(
        &mut self,
        project: &str,
        frame: &BoardFrame,
        cx: &mut Context<Self>,
    ) {
        self.cards.set_project(Some(project));
        let wanted: Vec<(String, Column, bool, Option<String>)> = frame
            .shown
            .iter()
            .map(|w| {
                let column = frame.column(w);
                let id = w.item.id.clone();
                let plan = self.carried_plan(&id, cx);
                (id, column, w.item.pr_number.is_some(), plan)
            })
            .collect();
        let wanted_prs: HashSet<&str> = wanted
            .iter()
            .filter(|(_, column, attached, _)| *column == Column::Review && *attached)
            .map(|(id, ..)| id.as_str())
            .collect();
        let wanted_previews: HashSet<&str> = if frame.merge_enabled {
            frame
                .shown
                .iter()
                .filter(|w| {
                    frame.column(w) == Column::Review
                        && pr_number(w).is_some()
                        && frame.merge_entry_for(w).is_none_or(|m| !m.in_line)
                })
                .map(|w| w.item.id.as_str())
                .collect()
        } else {
            HashSet::new()
        };
        let wanted_plans: HashSet<&str> = wanted
            .iter()
            .filter(|(_, column, _, _)| *column == Column::Implementing)
            .filter_map(|(_, _, _, plan)| plan.as_deref())
            .collect();
        self.cards
            .prs
            .retain(|id, _| wanted_prs.contains(id.as_str()));
        self.cards
            .previews
            .retain(|id, _| wanted_previews.contains(id.as_str()));
        self.cards
            .plans
            .retain(|path, _| wanted_plans.contains(path.as_str()));
        self.cards
            .plan_progress
            .borrow_mut()
            .retain(|path, _| wanted_plans.contains(path.as_str()));
        for (id, column, attached, plan) in wanted {
            if column == Column::Review && attached && !self.cards.prs.contains_key(&id) {
                let (query, changed) = pr_query(&self.services, &id, cx);
                let last = self.kept_reads.read(cx).of(&id).pr;
                query.update(cx, |q, _| q.seed(last));
                let observed = cx.observe(&query, |_, _, cx| cx.notify());
                self.cards
                    .prs
                    .insert(id.clone(), (query, changed, observed));
            }
            if wanted_previews.contains(id.as_str()) && !self.cards.previews.contains_key(&id) {
                self.want_join_preview(project, &id, cx);
            }
            let Some(path) = plan.filter(|_| column == Column::Implementing) else {
                continue;
            };
            if !self.cards.plans.contains_key(&path) {
                let read =
                    fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await });
                let query = self.services.query(path.clone(), &[Topic::Docs], read, cx);
                let observed = cx.observe(&query, |_, _, cx| cx.notify());
                self.cards.plans.insert(path, (query, observed));
            }
        }
    }

    pub(super) fn want_join_preview(&mut self, project: &str, id: &str, cx: &mut Context<Self>) {
        if self.is_practice()
            || self.cards.previews.contains_key(id)
            || !self.services.merge_lines.read(cx).enabled(cx)
        {
            return;
        }
        let read = fetch(|c: Arc<RpcClient>, ws: String| rpc_preview_join(c, ws));
        let query = self.services.scoped_query(
            id.to_string(),
            &[Topic::MergeLine, Topic::Workstreams],
            events::for_project(project.to_string()),
            read,
            cx,
        );
        let observed = cx.observe(&query, |_, _, cx| cx.notify());
        self.cards
            .previews
            .insert(id.to_string(), (query, observed));
    }

    pub(super) fn preview_query(&self, id: &str) -> Option<JoinPreviewQuery> {
        self.cards.previews.get(id).map(|(q, _)| q.clone())
    }

    pub(super) fn join_preview_for(&self, id: &str, cx: &App) -> Option<MergeJoinPreview> {
        if let Some(preview) = self.practice_preview(id, cx) {
            return Some(preview);
        }
        #[cfg(feature = "test-support")]
        if let Some(preview) = self.services.merge_lines.read(cx).test_preview(id) {
            return Some(preview);
        }
        self.cards
            .previews
            .get(id)?
            .0
            .read(cx)
            .last()
            .cloned()
            .flatten()
    }

    pub(crate) fn toggle_fold(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.cards.open_folds.remove(id) {
            self.cards.open_folds.insert(id.to_string());
        }
        cx.notify();
    }

    pub(super) fn card(
        &self,
        placed: &Placed,
        column: Column,
        frame: &BoardFrame,
        ask: Option<&Ask>,
        segment: Option<LineSegment>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let w = &placed.view;
        let id = w.item.id.clone();
        let key = format!("card:{id}");
        let archiving = self.props.archiving.contains(&id);
        let live = frame.live_of(&id);
        let merge_entry = frame.merge_entry_for(w);
        let needs_merge_ok = merge_entry.is_some_and(|m| m.in_line && entry_needs_ok(m.entry));
        let waiting = needs_merge_ok
            || ask.is_some()
            || live.is_some_and(|l| l.activity == fleet::Activity::NeedsYou);
        let hover = if waiting {
            t.warn.opacity(0.7)
        } else {
            t.ink_dim.opacity(0.5)
        };
        let state = CardState {
            workstream: w,
            column,
            live,
            ask,
            waiting,
            driven: frame.driving.contains(&id),
            merge_entry,
        };
        let progress = self.card_progress(w, column, cx);
        let session_info = self.sessions_of(&id, cx);
        let preview = (frame.merge_enabled && column == Column::Review)
            .then(|| self.join_preview_for(&id, cx))
            .flatten();
        let draggable = frame.merge_enabled
            && frame.connected
            && column == Column::Review
            && !archiving
            && can_drag_card(&frame.merge_lines, &id, preview.as_ref());
        let drag_foot = merge_entry.map(|m| merge_foot(m, now_ms()));
        let has_detail_trigger = drag_foot.as_ref().is_some_and(|f| f.detail_trigger);
        let drag_pr = merge_entry
            .map(|m| m.entry.pr_number)
            .or_else(|| pr_number(w))
            .unwrap_or(0);
        let body = div()
            .id(SharedString::from(format!("{key}:body")))
            .px(zpx(12.0))
            .py(zpx(11.0))
            .flex()
            .flex_col()
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|s| s.bg(t.panel_2))
            .on_click(self.on_open_card(id.clone(), cx))
            .when(draggable, |el| {
                let (id, title, branch) = (id.clone(), w.item.title.clone(), place(w));
                let dot = column.dot(t);
                let has_bar = segment.is_some();
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &gpui::MouseDownEvent, _, _| {
                        this.begin_drag_candidate(
                            merge::DragSeed {
                                workstream_id: id.clone(),
                                title: title.clone(),
                                branch: branch.clone(),
                                pr_number: drag_pr,
                                foot: drag_foot.clone(),
                                column_dot: dot,
                                has_bar,
                            },
                            e.position,
                        );
                    }),
                )
            })
            .child(self.card_title(&state, &t, cx))
            .child(card_place(placed, session_info.clone(), cx))
            .children(Self::card_line(live, ask, waiting).map(|line| {
                div()
                    .mt(zpx(6.0))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(line)
            }))
            .children(progress.map(|(done, total)| {
                div()
                    .mt(zpx(10.0))
                    .h(zpx(4.0))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(t.panel_2)
                    .child(
                        div()
                            .h_full()
                            .w(relative(done as f32 / total as f32))
                            .bg(t.accent),
                    )
            }))
            .child(self.card_foot(
                &state,
                progress,
                session_info,
                frame.connected,
                cx.weak_entity(),
                cx,
            ));
        let card = tracked(
            key.clone(),
            div()
                .id(SharedString::from(key))
                .relative()
                .rounded(zpx(5.0))
                .border_1()
                .border_color(if waiting { t.warn.opacity(0.4) } else { t.edge })
                .bg(if waiting {
                    t.warn.opacity(0.07)
                } else {
                    t.panel
                })
                .shadow(elevation::card(cx))
                .hover(move |s| s.border_color(hover))
                .when(archiving, |el| el.opacity(0.5))
                .when(has_detail_trigger, |el| {
                    let anchors = self.detail_anchors.clone();
                    let ws_id = id.clone();
                    el.child(
                        canvas(
                            move |bounds, _, _| {
                                anchors.borrow_mut().insert(ws_id.clone(), bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                })
                .children(segment.map(|seg| merge::render_line_gutter(seg, &t)))
                .children(segment.map(|seg| merge::render_card_bar(seg.role, &t)))
                .child(body)
                .children(self.fold(placed, cx)),
        );
        // `ProjectPage`'s `onCardContextMenu`: a folder project's cards have no menu.
        if frame.folder {
            card.into_any_element()
        } else {
            let id = w.item.id.clone();
            let wants_preview = frame.merge_enabled
                && frame.connected
                && pr_number(w).is_some()
                && merge_entry.is_none_or(|m| !m.in_line);
            // Read on the click that opens the menu, so painting the board reads no session.
            let want = cx.listener(move |this: &mut Self, _, _, cx| {
                this.cancel_drag(cx);
                this.close_detail_popover(cx);
                if this.carried_plan(&id, cx).is_some() {
                    this.want_plan_keys(&id, cx);
                }
                if wants_preview && let Some(project) = this.props.project.clone() {
                    this.want_join_preview(&project, &id, cx);
                }
                cx.notify();
            });
            card.on_mouse_down(MouseButton::Right, want)
                .context_menu(self.card_menu(w, cx))
                .into_any_element()
        }
    }

    pub(super) fn folder_project(&self, path: &str, cx: &App) -> bool {
        self.project(path, cx)
            .is_some_and(|p| p.source == ProjectSource::Folder)
    }

    fn sessions_of(&self, id: &str, cx: &App) -> Option<(Harness, Option<String>)> {
        let sessions = self.services.sessions.read(cx).last()?;
        newest(sessions, id).map(|a| {
            let model = a.session.model.as_deref();
            let shown = model_display_name(model).or_else(|| model.map(str::to_string));
            (a.session.harness, shown)
        })
    }

    fn goal_label(&self, id: &str, cx: &App) -> Option<String> {
        self.services
            .sessions
            .read(cx)
            .last()?
            .iter()
            .filter(|a| a.session.workstream_id == id)
            .filter_map(|a| a.session.goal.as_ref())
            .find(|g| g.status.is_live())
            .map(|g| format!("goal {}/{}", g.iteration, g.max_iterations))
    }

    fn card_title(&self, state: &CardState<'_>, t: &Tokens, cx: &App) -> AnyElement {
        let w = state.workstream;
        let id = &w.item.id;
        let live = state.live.filter(|_| !state.waiting);
        let mark = if self.props.archiving.contains(id) {
            Some(Navigation::archiving_mark(
                format!("card-archiving:{id}"),
                Size::Xs,
                t,
            ))
        } else if let Some(live) = live {
            Some(dot::pulsing(
                format!("card-dot:{id}"),
                6.0,
                activity_fill(Some(live.activity), t),
                live.activity.running(),
            ))
        } else {
            (state.column != Column::Planning).then(|| {
                div()
                    .flex_none()
                    .size(zpx(7.0))
                    .rounded_full()
                    .bg(state.column.dot(*t))
                    .into_any_element()
            })
        };
        div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .children(mark)
            .when(state.driven, |el| {
                el.child(
                    div()
                        .flex_none()
                        .font_family(fonts::MONO)
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child("◎"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(w.item.title.clone()),
            )
            .children(
                self.goal_label(id, cx)
                    .map(|label| badge(label, Tone::Dim, cx)),
            )
            .into_any_element()
    }

    /// The ask's question, else what a waiting card's agent waits on.
    fn card_line(live: Option<&Live>, ask: Option<&Ask>, waiting: bool) -> Option<String> {
        match ask {
            Some(ask) => ask.question.clone(),
            None => live.filter(|_| waiting)?.line.clone(),
        }
    }

    fn card_progress(
        &self,
        w: &WorkstreamView,
        column: Column,
        cx: &App,
    ) -> Option<(usize, usize)> {
        let path = self
            .carried_plan(&w.item.id, cx)
            .filter(|_| column == Column::Implementing)?;
        let doc = self.cards.plans.get(&path)?.0.read(cx).last()?;
        self.cards
            .cached_progress(&path, doc.mtime_ms, &doc.content)
    }

    fn card_foot(
        &self,
        state: &CardState<'_>,
        progress: Option<(usize, usize)>,
        session_info: Option<(Harness, Option<String>)>,
        connected: bool,
        board: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let (w, column, live, ask, waiting) = (
            state.workstream,
            state.column,
            state.live,
            state.ask,
            state.waiting,
        );
        let t = tokens(cx);
        let id = &w.item.id;
        if let Some(matched) = state.merge_entry {
            let foot = merge_foot(matched, now_ms());
            return merge::render_merge_foot(&foot, id, connected, board, &t, cx);
        }
        let mono = || div().font_family(fonts::MONO).typed(Type::Meta);
        let left: Vec<AnyElement> = if waiting {
            let since = match ask {
                Some(ask) => ask.since,
                None => live
                    .and_then(|l| l.session.as_deref())
                    .and_then(|s| live::get(s, cx))
                    .and_then(|m| m.read(cx).entry().and_then(|e| e.awaiting_since)),
            };
            let label = since.map_or_else(
                || "Waiting".to_string(),
                |since| format!("Waited {}", compact_age(since, now_ms())),
            );
            vec![waited_chip(label, &t).into_any_element()]
        } else {
            let pr = (column == Column::Review)
                .then(|| pr_number(w))
                .flatten()
                .map(|n| {
                    if let Some(status) = self.practice_pr_status(id, cx) {
                        return pr_summary(n, Some(&status));
                    }
                    let lookup = self
                        .cards
                        .prs
                        .get(id)
                        .and_then(|(q, _, _)| q.read(cx).last());
                    pr_summary(
                        n,
                        known_pr(lookup).filter(|s| s.state != LookupState::Closed),
                    )
                });
            let summary = pr
                .or_else(|| live.and_then(|l| l.line.clone()))
                .or_else(|| {
                    (column == Column::Planning).then(|| stage_label(w.item.stage).to_string())
                });
            let count = |n: u32, sign: char, color: Hsla| {
                (n > 0).then(|| {
                    mono()
                        .flex_none()
                        .text_color(color)
                        .child(format!("{sign}{}", compact_count(n.into())))
                        .into_any_element()
                })
            };
            [
                count(w.git.additions, '+', t.diff_add),
                count(w.git.deletions, '−', t.diff_del),
                summary.map(|s| {
                    mono()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_dim)
                        .child(s)
                        .into_any_element()
                }),
            ]
            .into_iter()
            .flatten()
            .collect()
        };
        let sans = |text: &'static str, color: Hsla| {
            div()
                .typed(Type::Meta)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(text)
        };
        let right = match (ask, waiting) {
            (Some(_), _) => Some(mono().text_color(t.ink_dim).child("answer below ↓")),
            (None, true) => Some(sans("Answer", t.accent)),
            (None, false) => progress
                .map(|(done, total)| format!("{}%", (done * 100 + total / 2) / total))
                .or_else(|| session_info.and_then(|(_, model)| model))
                .map(|text| mono().text_color(t.ink_4).child(text)),
        };
        div()
            .mt(zpx(8.0))
            .flex()
            .min_w_0()
            .items_center()
            .gap(zpx(8.0))
            .children(left)
            .children(right.map(|r| r.ml_auto().flex_none()))
            .into_any_element()
    }

    /// `SubWorkstreams`.
    fn fold(&self, placed: &Placed, cx: &mut Context<Self>) -> Option<AnyElement> {
        if placed.children.is_empty() {
            return None;
        }
        let t = tokens(cx);
        let id = placed.view.item.id.clone();
        let open = self.cards.open_folds.contains(&id);
        let count = placed.children.len();
        let label = match count {
            1 => "1 sub-workstream".to_string(),
            n => format!("{n} sub-workstreams"),
        };
        let toggle_id = format!("card-fold:{id}");
        let ink = t.ink;
        let toggle = tracked(
            toggle_id.clone(),
            div()
                .id(SharedString::from(toggle_id))
                .relative()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .cursor_pointer()
                .tab_index(0)
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .hover(move |s| s.text_color(ink))
                .focus_visible(move |s| s.text_color(ink))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(&id, cx)))
                .child(icon(
                    if open {
                        Key::ChevronDown
                    } else {
                        Key::ChevronRight
                    },
                    Size::Xs,
                ))
                .child(label),
        );
        let rows = open.then(|| {
            div()
                .mt(zpx(4.0))
                .ml(zpx(4.0))
                .pl(zpx(6.0))
                .border_l_1()
                .border_color(t.edge)
                .flex()
                .flex_col()
                .children(
                    placed
                        .children
                        .iter()
                        .map(|(child, column)| self.fold_row(child, *column, cx)),
                )
        });
        Some(
            div()
                .px(zpx(12.0))
                .pb(zpx(11.0))
                .flex()
                .flex_col()
                .child(toggle)
                .children(rows)
                .into_any_element(),
        )
    }

    fn fold_row(
        &self,
        view: &WorkstreamView,
        column: Column,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = view.item.id.clone();
        let key = format!("card-child:{id}");
        let activity = self.card_live(view, cx).map(|l| l.activity);
        let mark = if self.props.archiving.contains(&id) {
            Navigation::archiving_mark(format!("card-child-archiving:{id}"), Size::Xs, &t)
        } else {
            dot::pulsing(
                format!("card-child-dot:{id}"),
                6.0,
                activity_fill(activity, &t),
                activity.is_some_and(fleet::Activity::running),
            )
        };
        tracked(
            key.clone(),
            row(SharedString::from(key), Tier::Compact, cx)
                .gap(zpx(8.0))
                .px(zpx(6.0))
                .on_click(self.on_open_card(id, cx))
                .child(mark)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::UiSm)
                        .text_color(t.ink_2)
                        .child(view.item.title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(fonts::MONO)
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child(column.label()),
                ),
        )
        .into_any_element()
    }
}

/// `Merged today`'s archived card: dimmed, its title and branch only.
pub(super) fn merged_card(title: &str, branch: &str, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    div()
        .px(zpx(12.0))
        .py(zpx(11.0))
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::card(cx))
        .opacity(0.8)
        .child(
            div()
                .truncate()
                .typed(Type::Body)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .child(title.to_string()),
        )
        .child(
            div()
                .mt(zpx(4.0))
                .truncate()
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(short_branch(branch).to_string()),
        )
}

pub(super) fn waited_chip(label: String, t: &Tokens) -> gpui::Div {
    div()
        .flex_none()
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .bg(t.warn.opacity(0.18))
        .font_family(fonts::MONO)
        .typed(Type::Meta)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.tints.q_label)
        .child(label)
}

/// The mono line under the title: the parent, the place and the harness, then the badges.
fn card_place(
    placed: &Placed,
    session: Option<(Harness, Option<String>)>,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let w = &placed.view;
    let line = [
        placed.parent_title.as_ref().map(|p| format!("↳ {p}")),
        Some(place(w)),
        session.map(|(h, _)| harness_short(h).to_string()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let inplace = w.item.worktree_mode == WorktreeMode::Inplace;
    let chips = [
        inplace.then_some("no worktree"),
        (inplace && !detached(w) && off_base(w)).then_some("off base"),
    ];
    div()
        .mt(zpx(4.0))
        .flex()
        .min_w_0()
        .items_center()
        .gap(zpx(6.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(line),
        )
        .children(
            chips
                .into_iter()
                .flatten()
                .map(|chip| badge(chip, Tone::Dim, cx)),
        )
}
