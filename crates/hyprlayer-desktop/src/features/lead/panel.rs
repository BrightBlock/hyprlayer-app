//! `LeadPanel.tsx`: the Lead's queue, the workstreams it drives, its stats and the host.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_core::Stage;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::workstream::PrState;
use hyprlayer_models::{AgentCaller, LeadView, PtyAgent, PtyAgentState, SessionState};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{anchor, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::dock::LeadDockView;
use super::meters::{host_meters, host_rows};
use super::threads::plain;
use crate::navigation::{BoardColumn as Column, column_of};

const STEPS: [&str; 4] = ["plan", "build", "validate", "merged"];

fn lead_spawned(lead: &LeadView, parent: Option<&str>) -> bool {
    parent.is_some_and(|parent| {
        lead.session_id.as_deref() == Some(parent) || lead.replaced.iter().any(|id| id == parent)
    })
}

pub(super) fn running_step(
    lead: &LeadView,
    view: &WorkstreamView,
    sessions: &[ActiveSession],
    ptys: &[PtyAgent],
) -> &'static str {
    STEPS
        .get(reached_step(lead, view, sessions, ptys))
        .copied()
        .unwrap_or("merged")
}

/// `reachedStep`: a working session names the step; an open PR alone is still build.
fn reached_step(
    lead: &LeadView,
    view: &WorkstreamView,
    sessions: &[ActiveSession],
    ptys: &[PtyAgent],
) -> usize {
    let working: Vec<Stage> = sessions
        .iter()
        .filter(|a| {
            a.session.workstream_id == view.item.id
                && a.session.working
                && (a.session.stage != Stage::General
                    || lead_spawned(lead, a.session.spawn_parent()))
        })
        .map(|a| a.session.stage)
        .chain(
            ptys.iter()
                .filter(|p| {
                    p.hooked
                        && p.workstream_id == view.item.id
                        && matches!(
                            p.state,
                            PtyAgentState::Working
                                | PtyAgentState::AwaitingPermission
                                | PtyAgentState::AwaitingQuestion
                        )
                })
                .filter_map(|p| {
                    let stage = p.stage.unwrap_or(Stage::General);
                    (stage != Stage::General
                        || lead_spawned(
                            lead,
                            p.spawned_by.as_ref().and_then(AgentCaller::session_id),
                        ))
                    .then_some(stage)
                }),
        )
        .collect();
    let building = working
        .iter()
        .any(|s| matches!(s, Stage::General | Stage::Implement | Stage::Revise));
    let validating = working
        .iter()
        .any(|s| matches!(s, Stage::Validate | Stage::Commit | Stage::Ship));
    match column_of(view, false) {
        Column::Merged => STEPS.len(),
        _ if building => 1,
        _ if validating => 2,
        Column::Review
            if matches!(
                view.item.stage,
                Stage::Validate | Stage::Commit | Stage::Ship | Stage::Revise
            ) =>
        {
            2
        }
        Column::Review | Column::Implementing => 1,
        _ => 0,
    }
}

fn has_open_pr(view: &WorkstreamView) -> bool {
    match view.item.observed_pr {
        Some(pr) => pr.state == PrState::Open,
        None => view.item.pr_number.is_some(),
    }
}

/// `prNumberOf`: a closed PR's number gives way to the attached one.
fn pr_number(view: &WorkstreamView) -> Option<u32> {
    view.item
        .observed_pr
        .filter(|p| p.state != PrState::Closed)
        .map(|p| p.number)
        .or(view.item.pr_number)
}

struct Section<'a> {
    id: &'static str,
    key: &'static str,
    title: &'a str,
    count: Option<String>,
    last: bool,
    waiting: bool,
}

fn empty(text: &'static str, t: Tokens) -> impl IntoElement {
    div()
        .px(zpx(12.0))
        .pb(zpx(12.0))
        .typed(Type::UiSm)
        .text_color(t.ink_4)
        .child(text)
}

/// `Stat` rows: the label left, the value right in tabular figures.
fn stat_list(rows: Vec<(&'static str, String)>, t: Tokens) -> impl IntoElement {
    div()
        .px(zpx(12.0))
        .pb(zpx(12.0))
        .flex()
        .flex_col()
        .gap(zpx(6.0))
        .typed(Type::Meta)
        .children(rows.into_iter().map(|(label, value)| {
            div()
                .flex()
                .justify_between()
                .gap(zpx(16.0))
                .child(div().text_color(t.ink_dim).child(label))
                .child(div().text_color(t.ink).tabular().child(value))
        }))
}

/// `DrivingRow`: the title, its PR, and the four-step progress strip.
fn driving_row(
    lead: &LeadView,
    view: &WorkstreamView,
    sessions: &[ActiveSession],
    ptys: &[PtyAgent],
    t: Tokens,
) -> AnyElement {
    let reached = reached_step(lead, view, sessions, ptys);
    let id = format!("lead-running:{}", view.item.id);
    tracked(
        id,
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .border_t_1()
            .border_color(t.edge_2)
            .p(zpx(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(view.item.title.clone()),
                    )
                    .children(pr_number(view).map(|n| {
                        div()
                            .flex_none()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(format!("#{n}"))
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap(zpx(3.0))
                    .children(STEPS.iter().enumerate().map(|(i, label)| {
                        let bar = match i.cmp(&reached) {
                            std::cmp::Ordering::Less => t.ok,
                            std::cmp::Ordering::Equal => t.accent,
                            std::cmp::Ordering::Greater => t.edge,
                        };
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(zpx(4.0))
                            .child(div().h(zpx(3.0)).rounded(zpx(1.0)).bg(bar))
                            .child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(if i == reached { t.ink } else { t.ink_4 })
                                    .child(*label),
                            )
                    })),
            ),
    )
    .into_any_element()
}

impl LeadDockView {
    /// The queued items, each with its order arrows and remove.
    fn queue_list(&self, project: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let items = self.queued(project, cx).unwrap_or_default();
        if items.is_empty() {
            return empty("Nothing queued", t).into_any_element();
        }
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let mut list = div()
            .px(zpx(12.0))
            .pb(zpx(12.0))
            .flex()
            .flex_col()
            .gap(zpx(4.0));
        for (at, item) in items.iter().enumerate() {
            let key = format!("lead-queue:{}", item.id);
            let mover = |delta: isize, key_icon: Key, id: &str, cx: &mut Context<Self>| {
                let (ids, project) = (ids.clone(), project.to_string());
                div()
                    .id(SharedString::from(format!("lead-move:{id}:{delta}")))
                    .text_color(t.ink_4)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let to = at as isize + delta;
                        if to < 0 || to as usize >= ids.len() {
                            return;
                        }
                        let mut order = ids.clone();
                        order.swap(at, to as usize);
                        this.reorder_lead_queue(&project, order, cx);
                    }))
                    .child(icon(key_icon, Size::Xs))
            };
            let (remove_id, project_path) = (item.id.clone(), project.to_string());
            list = list.child(tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .p(zpx(8.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .flex()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(mover(-1, Key::ArrowUp, &item.id, cx))
                            .child(mover(1, Key::ArrowDown, &item.id, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .text_color(t.ink)
                                    .child(plain(&item.title)),
                            )
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .line_clamp(2)
                                    .child(plain(&item.summary)),
                            )
                            .children(self.asked_by(item, cx)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("lead-remove:{}", item.id)))
                            .text_color(t.ink_4)
                            .cursor_pointer()
                            .hover(move |s| s.text_color(t.ink))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_lead_item(&project_path, &remove_id, cx)
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ),
            ));
        }
        list.into_any_element()
    }

    /// The driven workstreams the project lists, in the board's order.
    pub(super) fn driving(
        &self,
        project: &str,
        lead: &LeadView,
        cx: &gpui::App,
    ) -> Vec<WorkstreamView> {
        self.project_workstreams(project, cx)
            .into_iter()
            .filter(|w| lead.driving.contains(&w.item.id))
            .collect()
    }

    fn toggle_section(&mut self, section: &'static str, cx: &mut Context<Self>) {
        self.props.lead_state.toggle_section(section);
        let _ = self.nav.update(cx, |n, _| {
            n.state.lead.toggle_section(section);
            n.save();
        });
        cx.notify();
    }

    fn section(
        &self,
        spec: Section<'_>,
        body: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = tokens(cx);
        let open = !self.props.lead_state.is_collapsed(spec.key);
        let toggle_id = format!("{}-toggle", spec.id);
        let attention = !open && spec.waiting;
        let key = spec.key;
        let heading = div()
            .id(SharedString::from(toggle_id.clone()))
            .relative()
            .h(zpx(36.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .px(zpx(12.0))
            .cursor_pointer()
            .tab_index(0)
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink))
            .focus_visible(move |s| s.bg(t.panel_2).text_color(t.ink))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_section(key, cx)))
            .child(
                div()
                    .w(zpx(12.0))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(icon(
                        if open {
                            Key::ChevronDown
                        } else {
                            Key::ChevronRight
                        },
                        Size::Xs,
                    )),
            )
            .child(div().typed(Type::Label).child(spec.title.to_uppercase()))
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .children(attention.then(|| {
                        tracked(
                            format!("{}-waiting", spec.id),
                            div()
                                .relative()
                                .size(zpx(7.0))
                                .flex_none()
                                .rounded_full()
                                .bg(t.warn),
                        )
                    }))
                    .children(spec.count.map(|c| {
                        div()
                            .typed(Type::Meta)
                            .when(attention, |el| el.text_color(t.tints.q_label))
                            .child(c)
                    })),
            );
        tracked(
            spec.id,
            div()
                .relative()
                .flex_none()
                .when(!spec.last, |el| el.border_b_1().border_color(t.edge))
                .child(tracked(toggle_id, heading))
                .when(open, |el| el.child(body)),
        )
    }

    pub(crate) fn render_lead_panel(
        &self,
        project: &str,
        lead: &LeadView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let queued = self.queued(project, cx).map_or(0, |q| q.len());
        let views = self.project_workstreams(project, cx);
        let driving = self.driving(project, lead, cx);
        let others: Vec<&WorkstreamView> = views
            .iter()
            .filter(|w| Some(&w.item.id) != lead.workstream_id.as_ref())
            .collect();
        let max = self
            .services
            .settings
            .read(cx)
            .view()
            .map_or(0, |s| s.agent_control.lead().max_live_children);
        let stat_rows = vec![
            (
                "Spawned agents",
                format!("{} live · max {max}", lead.live_children),
            ),
            ("Workstreams", others.len().to_string()),
            (
                "Open PRs",
                others.iter().filter(|w| has_open_pr(w)).count().to_string(),
            ),
        ];
        let host = self.host_stats(cx);
        let threads = self.thread_rows(project, cx);
        let threads_waiting = self.threads.read(cx).has_waiting(project, cx);
        let queue = self.queue_list(project, cx);
        let sessions = self
            .services
            .sessions
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let ptys = self
            .services
            .ptys
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let running_waiting = driving.iter().any(|w| {
            sessions.iter().any(|a| {
                a.session.workstream_id == w.item.id
                    && matches!(
                        a.session.state,
                        SessionState::AwaitingPermission | SessionState::AwaitingQuestion
                    )
            }) || ptys.iter().any(|p| {
                p.hooked
                    && p.workstream_id == w.item.id
                    && matches!(
                        p.state,
                        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
                    )
            })
        });
        let running = if driving.is_empty() {
            empty("No workstreams running", t).into_any_element()
        } else {
            div()
                .children(
                    driving
                        .iter()
                        .map(|w| driving_row(lead, w, &sessions, &ptys, t)),
                )
                .into_any_element()
        };
        let host_section = host.map(|stats| {
            let body = match stats.cpu_percent {
                Some(cpu) => host_meters(&stats, cpu, cx),
                None => stat_list(host_rows(&stats).into_iter().collect(), t).into_any_element(),
            };
            self.section(
                Section {
                    id: "lead-host",
                    key: "host",
                    title: "Host",
                    count: Some(format!("{} cores", stats.cpus)),
                    last: true,
                    waiting: false,
                },
                body,
                cx,
            )
        });
        let stats_last = host_section.is_none();
        div()
            .id("lead-panel-scroll")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.panel_scroll)
            .child(self.section(
                Section {
                    id: "lead-panel-queue",
                    key: "queue",
                    title: "Queue",
                    count: Some(queued.to_string()),
                    last: false,
                    waiting: false,
                },
                queue,
                cx,
            ))
            .child(anchor(
                "lead-panel-running",
                self.section(
                    Section {
                        id: "lead-panel-running",
                        key: "running",
                        title: "Running",
                        count: Some(driving.len().to_string()),
                        last: false,
                        waiting: running_waiting,
                    },
                    running,
                    cx,
                ),
                cx,
            ))
            .children((!threads.is_empty()).then(|| {
                self.section(
                    Section {
                        id: "lead-panel-threads",
                        key: "threads",
                        title: "With other projects",
                        count: Some(threads.len().to_string()),
                        last: false,
                        waiting: threads_waiting,
                    },
                    div().children(threads),
                    cx,
                )
            }))
            .child(tracked(
                "lead-panel-host",
                anchor(
                    "lead-panel-host",
                    div()
                        .relative()
                        .flex_none()
                        .child(self.section(
                            Section {
                                id: "lead-panel-stats",
                                key: "stats",
                                title: "Stats",
                                count: None,
                                last: stats_last,
                                waiting: false,
                            },
                            stat_list(stat_rows, t),
                            cx,
                        ))
                        .children(host_section),
                    cx,
                ),
            ))
            .into_any_element()
    }
}
