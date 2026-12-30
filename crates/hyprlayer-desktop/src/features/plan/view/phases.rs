//! Phase rows, draft/tracking views, manual check-offs and draft footer for `PlanView`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, relative,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_ui::badge::chip;
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{compact as segmented, compact_segment as segment};
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::until::{Build, manual_titles};
use super::{PlanView, header_button, tracked_div};
use crate::features::goals::GoalRequest;
use crate::features::goals::checks::{CommandOutcome, criterion_outcome};
use crate::features::plan::tracker::{
    self, Approval, Mode, PhaseState, TaskState, Tracked, TrackedPhase, phase_line, phases_line,
    progress_label,
};
use crate::features::plan::widgets::task_box;
use crate::format::plural;
use crate::plan_doc::{CheckGroup, RowKind};

impl PlanView {
    pub(super) fn phase_collapsed(
        &self,
        index: usize,
        phase: &TrackedPhase,
        tracked: &Tracked,
    ) -> bool {
        let default = match tracked.mode {
            Mode::Draft => false,
            Mode::Tracking => tracked.all_done || Some(index + 1) != tracked.current_phase,
        };
        default != self.flipped.contains(&phase.label)
    }

    fn render_phase(
        &self,
        index: usize,
        phase: &TrackedPhase,
        tracked: &Tracked,
        action: Option<AnyElement>,
        outcomes: &[CommandOutcome],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let collapsed = self.phase_collapsed(index, phase, tracked);
        let tracking = tracked.mode == Mode::Tracking;
        let title = if phase.label.is_empty() {
            phase.name.clone()
        } else {
            format!("Phase {} — {}", phase.label, phase.name)
        };
        let color = match (tracking, phase.state) {
            (false, _) => t.ink_2,
            (true, PhaseState::Done) => t.ok,
            (true, PhaseState::InProgress) => t.ink,
            (true, PhaseState::Pending) => t.ink_4,
        };
        let label = phase.label.clone();
        let toggle_id = format!("plan-phase:{}", phase.label);
        let header = div()
            .flex()
            .items_start()
            .gap(zpx(8.0))
            .child(tracked_div(
                &toggle_id,
                div()
                    .id(SharedString::from(toggle_id.clone()))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(zpx(6.0))
                    .cursor_pointer()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.flipped.remove(&label) {
                            this.flipped.insert(label.clone());
                        }
                        cx.notify();
                    }))
                    .child(div().mt(zpx(3.0)).child(icon(
                        if collapsed {
                            Key::ChevronRight
                        } else {
                            Key::ChevronDown
                        },
                        Size::Xs,
                    )))
                    .child(div().min_w_0().child(title))
                    .when(tracking && phase.state == PhaseState::InProgress, |el| {
                        el.child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .child("· in progress"),
                        )
                    }),
            ))
            .children(action);
        let body =
            div()
                .pl(zpx(18.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .when(!collapsed, |body| {
                    body.children(row_groups(phase).into_iter().map(|(label, rows)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(zpx(8.0))
                            .children(label.map(|label| {
                                div().typed(Type::Meta).text_color(t.ink_4).child(label)
                            }))
                            .children(rows.into_iter().map(|row| {
                                let done = row.state == TaskState::Done;
                                let outcome = match row.kind {
                                    RowKind::Check(group) => criterion_outcome(
                                        &row.title,
                                        group == Some(CheckGroup::Manual),
                                        outcomes,
                                    ),
                                    RowKind::Task => None,
                                };
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(zpx(9.0))
                                    .typed(Type::Body)
                                    .child(task_box(done, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_color(if done { t.ink_4 } else { t.ink_2 })
                                            .when(done && tracking, |el| el.line_through())
                                            .child(row.title.clone()),
                                    )
                                    .children(outcome.map(|o| outcome_tag(o, cx)))
                            }))
                    }))
                });
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .child(header)
            .child(body)
            .into_any_element()
    }

    pub(super) fn render_draft(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(plan) = &self.plan else {
            return div().into_any_element();
        };
        let status = plan.status.clone().unwrap_or_else(|| "draft".into());
        let attention = matches!(
            status.to_lowercase().as_str(),
            "draft" | "awaiting approval"
        );
        let status_text = {
            let mut chars = status.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        };
        let mut chips = div()
            .flex()
            .flex_wrap()
            .gap(zpx(6.0))
            .child(chip("Plan", t.panel_2, t.ink))
            .child(if attention {
                chip(status_text, t.warn.opacity(0.18), t.warn_ink)
            } else {
                chip(status_text, t.panel_2, t.ink_2)
            });
        if let Some(author) = &plan.author {
            chips = chips
                .child(chip(author.clone(), t.panel_2, t.ink_dim).font_weight(FontWeight::NORMAL));
        }
        let mut col = div()
            .px(zpx(18.0))
            .py(zpx(20.0))
            .flex()
            .flex_col()
            .gap(zpx(18.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .typed(Type::H3)
                            .text_color(t.ink)
                            .child(plan.title.clone()),
                    )
                    .child(chips),
            );
        if tracked.phases.is_empty() {
            return col
                .child(
                    div()
                        .typed(Type::BodyLg)
                        .text_color(t.ink_2)
                        .child(plan.body.clone()),
                )
                .into_any_element();
        }
        if !plan.overview.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("OVERVIEW"),
                    )
                    .child(
                        div()
                            .typed(Type::BodyLg)
                            .text_color(t.ink_2)
                            .child(plan.overview.clone()),
                    ),
            );
        }
        for (i, phase) in tracked.phases.iter().enumerate() {
            col = col.child(self.render_phase(i, phase, tracked, None, &[], cx));
        }
        col.into_any_element()
    }

    pub(super) fn goal_action(&self, tracked: &Tracked, cx: &App) -> Option<(String, GoalRequest)> {
        if tracked.mode != Mode::Tracking || !self.indexed(cx) {
            return None;
        }
        if let Some(goal) = self.live_goal(cx) {
            let label = format!("Goal {}/{}", goal.iteration, goal.limits.max_iterations);
            return Some((label, GoalRequest::Edit(goal.id.clone())));
        }
        if tracked.phases.is_empty() {
            return None;
        }
        let start = self.sheet_request(Vec::new(), manual_titles(tracked.phases.iter()), None);
        Some((
            "Run plan until met".into(),
            GoalRequest::Start(Box::new(start)),
        ))
    }

    /// Per-phase "Run phase until met", offered only while no goal builds this plan.
    pub(super) fn phase_actions(&self, tracked: &Tracked, cx: &App) -> bool {
        tracked.mode == Mode::Tracking && self.indexed(cx) && self.live_goal(cx).is_none()
    }

    pub(super) fn render_tracking(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(plan) = &self.plan else {
            return div().into_any_element();
        };
        // `PlanAside`'s lifecycle slot: its badge replaces Build/Done and its body sits above the phases.
        let lifecycle = self.lifecycle.as_ref().filter(|l| l.mounted(cx)).map(|l| {
            let badge = l.badge(tracked, cx);
            let body = l.render_body(tracked, cx);
            (badge, body)
        });
        let (badge, badge_bg, detail) = match lifecycle.as_ref().and_then(|(b, _)| b.clone()) {
            Some(b) => (b.label, b.color, b.detail),
            None if tracked.all_done => ("Done", t.ok, phase_line(tracked)),
            None => ("Build", t.info, phase_line(tracked)),
        };
        let steps = lifecycle.map(|(_, body)| body).unwrap_or_default();
        let (num, den) = tracked.progress;
        let fraction = if den == 0 {
            0.0
        } else {
            num as f32 / den as f32
        };
        let mut header = div()
            .px(zpx(18.0))
            .pt(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .child(
                div()
                    .typed(Type::H3)
                    .text_color(t.ink)
                    .child(plan.title.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(tracked_div(
                        "plan-badge",
                        chip(badge, badge_bg, t.accent_ink).relative(),
                    ))
                    .children(detail.map(|l| {
                        tracked_div(
                            "plan-badge-detail",
                            div()
                                .relative()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .child(l),
                        )
                    })),
            )
            .child(
                div()
                    .mt(zpx(4.0))
                    .h(zpx(5.0))
                    .w_full()
                    .rounded(zpx(3.0))
                    .bg(t.panel_2)
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded(zpx(3.0))
                            .bg(t.ink),
                    ),
            );
        if tracked.total > 0 {
            header = header.child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .child(progress_label(tracked)),
            );
        }
        if !tracked.open_manual.is_empty() {
            header = header.child(self.render_open_manual(tracked, cx));
        }

        let actions = self.phase_actions(tracked, cx);
        let outcomes = self.outcomes(cx);
        let current = tracked.current_phase.unwrap_or(1) - 1;
        let open: Vec<usize> = (0..tracked.phases.len())
            .filter(|i| tracked.phases[*i].state != PhaseState::Done)
            .collect();
        let remaining: Vec<usize> = open
            .iter()
            .copied()
            .filter(|i| *i >= current)
            .chain(open.iter().copied().filter(|i| *i < current))
            .collect();
        let completed: Vec<usize> = (0..tracked.phases.len())
            .filter(|i| tracked.phases[*i].state == PhaseState::Done)
            .collect();
        let mut phases = div()
            .px(zpx(18.0))
            .pt(zpx(20.0))
            .pb(zpx(18.0))
            .flex()
            .flex_col()
            .gap(zpx(18.0));
        for i in remaining.iter().copied() {
            let phase = &tracked.phases[i];
            let action = actions.then(|| self.phase_action(phase, tracked, cx));
            phases = phases.child(self.render_phase(i, phase, tracked, action, &outcomes, cx));
        }
        if !completed.is_empty() {
            let collapsed = !remaining.is_empty() != self.completed_flipped;
            let mut section = div()
                .flex()
                .flex_col()
                .gap(zpx(18.0))
                .when(!remaining.is_empty(), |el| {
                    el.border_t_1().border_color(t.edge).pt(zpx(16.0))
                })
                .child(tracked_div(
                    "plan-completed",
                    div()
                        .id("plan-completed")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink_4)
                        .hover(move |s| s.text_color(t.ink_2))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.completed_flipped = !this.completed_flipped;
                            cx.notify();
                        }))
                        .child(icon(
                            if collapsed {
                                Key::ChevronRight
                            } else {
                                Key::ChevronDown
                            },
                            Size::Xs,
                        ))
                        .child("Completed")
                        .child(
                            div()
                                .font_weight(FontWeight::NORMAL)
                                .tabular()
                                .child(format!("· {}", plural(completed.len(), "phase"))),
                        ),
                ));
            if !collapsed {
                for i in completed {
                    section = section.child(self.render_phase(
                        i,
                        &tracked.phases[i],
                        tracked,
                        None,
                        &outcomes,
                        cx,
                    ));
                }
            }
            phases = phases.child(section);
        }
        if tracked.phases.is_empty() {
            phases = phases.child(
                div()
                    .typed(Type::BodyLg)
                    .text_color(t.ink_2)
                    .child(plan.body.clone()),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(tracked_div("plan-header", header.relative()))
            .children(steps)
            .child(phases)
            .into_any_element()
    }

    fn phase_action(
        &self,
        phase: &TrackedPhase,
        tracked: &Tracked,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("plan-phase-goal:{}", phase.label);
        let start = self.sheet_request(
            vec![phase.label.clone()],
            manual_titles(tracked.phases.iter().filter(|p| p.label == phase.label)),
            None,
        );
        tracked_div(
            &id,
            header_button(&id, "Run phase until met", cx).on_click(
                cx.listener(move |this, _, _, cx| this.open_start_tab(start.clone(), cx)),
            ),
        )
        .into_any_element()
    }

    fn render_open_manual(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let writable = self.indexed(cx);
        let collapsed = self.manual_collapsed;
        let mut list = div().mt(zpx(8.0)).flex().flex_col().gap(zpx(8.0));
        if !collapsed {
            for open in &tracked.open_manual {
                let id = format!("plan-check:{}", open.key);
                let (key, title) = (open.key.clone(), open.title.clone());
                let busy = self.checking.contains(&open.key);
                let row = div()
                    .id(SharedString::from(id.clone()))
                    .relative()
                    .flex()
                    .items_start()
                    .gap(zpx(9.0))
                    .typed(Type::Body)
                    .child(task_box(false, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.ink_2)
                            .child(open.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(zpx(4.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(format!("Phase {}", open.phase)),
                    )
                    .when(busy, |el| el.opacity(0.5))
                    .when(writable && !busy, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.check_off(key.clone(), title.clone(), cx)
                            }))
                    });
                list = list.child(tracked_div(&id, row));
            }
        }
        div()
            .mt(zpx(4.0))
            .px(zpx(12.0))
            .py(zpx(10.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .child(tracked_div(
                "plan-manual",
                div()
                    .id("plan-manual")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .cursor_pointer()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.manual_collapsed = !this.manual_collapsed;
                        cx.notify();
                    }))
                    .child(icon(
                        if collapsed {
                            Key::ChevronRight
                        } else {
                            Key::ChevronDown
                        },
                        Size::Xs,
                    ))
                    .child(format!(
                        "OPEN MANUAL CHECKS · {}",
                        tracked.open_manual.len()
                    )),
            ))
            .child(list)
            .into_any_element()
    }

    fn approve_button(&self, approve: Approval, cx: &mut Context<Self>) -> Option<AnyElement> {
        let blocked = match approve {
            Approval::Hidden => return None,
            Approval::Ready => None,
            Approval::Blocked(reason) => Some(reason),
        };
        // Settings name the harness; until they land, a launch would fall back to Claude.
        let busy = self.building() || self.services.app_settings(cx).is_none();
        let label = if self.approving {
            "Approving…"
        } else {
            "Approve & build"
        };
        // `size="sm"` with `h-[26px]`.
        let el = button("plan-approve", label, Variant::Primary, Ground::Panel, cx)
            .no_tab_stop()
            .h(zpx(26.0))
            .px(zpx(8.0))
            .typed(Type::UiSm)
            .font_weight(FontWeight::SEMIBOLD);
        let el = match blocked {
            Some(reason) => el
                .inert(true, cx)
                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
            None if busy => el.inert(true, cx),
            None => el.on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
        };
        Some(track::tracked("plan-approve", el).into_any_element())
    }

    pub(super) fn render_footer(
        &self,
        tracked: &Tracked,
        approve: Approval,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let draft_row = div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .when(!tracked.phases.is_empty(), |el| {
                // Shrinks and wraps so the button keeps its width in a narrow aside.
                el.child(
                    div()
                        .min_w_0()
                        .typed(Type::Meta)
                        .tabular()
                        .text_color(t.ink_4)
                        .child(phases_line(tracked)),
                )
            })
            .child(div().flex_1())
            .children(self.approve_button(approve, cx));
        let footer = div()
            .flex_none()
            .px(zpx(18.0))
            .py(zpx(10.0))
            .border_t_1()
            .border_color(t.edge_2);
        // Only a plan the user could approve can be built under a goal.
        if approve != Approval::Ready {
            return footer.child(draft_row).into_any_element();
        }
        let build = self.build;
        let picker = segmented(
            [
                segment(
                    "plan-build-mode:once",
                    "Build once",
                    build == Build::Once,
                    Ground::Panel,
                    cx,
                )
                .when(build == Build::Once, |el| {
                    el.font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_build(Build::Once, window, cx)),
                ),
                segment(
                    "plan-build-mode:until",
                    "Build until met",
                    build == Build::Until,
                    Ground::Panel,
                    cx,
                )
                .when(build == Build::Until, |el| {
                    el.font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_build(Build::Until, window, cx)),
                ),
            ],
            cx,
        );
        let body = match build {
            Build::Once => draft_row.into_any_element(),
            Build::Until => self.render_until(tracked, cx),
        };
        footer
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(div().flex().child(picker))
            .child(body)
            .into_any_element()
    }
}

fn outcome_tag(outcome: &CommandOutcome, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let pass = outcome.outcome == hyprlayer_models::GoalCheckOutcome::Pass;
    let text = match (pass, outcome.exit_code) {
        (true, _) => "passed".to_string(),
        (false, Some(code)) => format!("exit {code}"),
        (false, None) => outcome.outcome.as_str().to_string(),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .typed(Type::Meta)
        .text_color(if pass { t.ok } else { t.bad_ink })
        .child(icon(if pass { Key::Check } else { Key::Warning }, Size::Xs))
        .child(text)
        .into_any_element()
}

/// Tasks first and unlabeled, then each run of checks under its group's label.
fn row_groups(phase: &TrackedPhase) -> Vec<(Option<&'static str>, Vec<&tracker::TrackedRow>)> {
    let work: Vec<_> = phase
        .rows
        .iter()
        .filter(|r| r.kind == RowKind::Task)
        .collect();
    let initial: Vec<(Option<&'static str>, Vec<&tracker::TrackedRow>)> = (!work.is_empty())
        .then_some((None, work))
        .into_iter()
        .collect();
    phase.rows.iter().fold(initial, |mut groups, row| {
        if let RowKind::Check(group) = row.kind {
            let label = match group {
                Some(CheckGroup::Automated) => "Automated checks",
                Some(CheckGroup::Manual) => "Manual checks",
                None => "Checks",
            };
            match groups.last_mut() {
                Some((Some(last), rows)) if *last == label => rows.push(row),
                _ => groups.push((Some(label), vec![row])),
            }
        }
        groups
    })
}
