//! Goal, run-in, other-checks, manual pages, sidebar nav items and footer for `GoalView`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, FontWeight, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_models::{GoalCheck, GoalSource, Harness, Stage};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{compact as segmented, compact_segment as segment};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::form::Field;
use super::{GoalView, NavItem};
use crate::features::goals::checks::{hit_limit, LimitField};
use crate::features::goals::sheet::{self, model_choices, ManualItem, RunIn, SheetPhase, Unit};
use crate::features::goals::{
    harness_label, permission_label, stage_permission, GoalRequest, Target, HARNESSES, PERMISSIONS,
};
use crate::plan_doc as doc;

fn stage_label(stage: Stage) -> String {
    let s = stage.as_str();
    s[..1].to_uppercase() + &s[1..]
}

impl GoalView {
    pub(super) fn section(&self, label: &str, content: impl IntoElement, cx: &App) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(tokens(cx).ink_dim)
                    .child(label.to_uppercase()),
            )
            .child(content)
            .into_any_element()
    }

    pub(super) fn render_goal_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let unit = self.unit(cx);
        let hit = match &self.request {
            Some(GoalRequest::Extend(_)) => {
                hit_limit(self.goal_detail(cx).and_then(|d| d.goal.end_reason))
            }
            _ => None,
        };
        let mut col = div().flex().flex_col().gap(zpx(16.0));
        if let Some(spec) = self.spec.as_ref().filter(|s| s.source_ref.is_some()) {
            let from = match spec.source {
                GoalSource::Research => "From research",
                GoalSource::Validation => "From validation findings",
                _ => "From plan",
            };
            let reference =
                doc::basename(spec.source_ref.as_deref().unwrap_or_default()).to_string();
            let phase = spec
                .source_phase
                .as_ref()
                .map(|p| format!(" · Phase {p}"))
                .unwrap_or_default();
            col = col.child(
                div()
                    .flex()
                    .gap(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(from)
                    .child(div().typed(Type::Meta).text_color(t.ink_2).child(reference))
                    .child(phase),
            );
        }
        let condition = self.field(Field::Condition, "", window, cx);
        col = col.child(self.section("Condition", condition, cx));
        let work = self.field(Field::WorkPrompt, "", window, cx);
        col = col.child(self.section("Work prompt", work, cx));
        let limit = |this: &mut Self,
                     label: &'static str,
                     field: Field,
                     which: LimitField,
                     suffix: Option<&'static str>,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            let input = this.field(field, "", window, cx);
            let warn = hit == Some(which);
            div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(label)
                .child(
                    div()
                        .w(zpx(96.0))
                        .rounded(zpx(3.0))
                        .when(warn, |el| {
                            el.border_1().border_color(t.warn).bg(t.warn.opacity(0.1))
                        })
                        .child(input),
                )
                .children(suffix)
        };
        let budget = match unit {
            Unit::Usd => limit(
                self,
                "Budget $",
                Field::Cost,
                LimitField::Budget,
                None,
                window,
                cx,
            ),
            Unit::Tokens => limit(
                self,
                "Tokens",
                Field::Tokens,
                LimitField::Budget,
                None,
                window,
                cx,
            ),
        };
        let limits = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(20.0))
            .child(limit(
                self,
                "Iterations",
                Field::Iterations,
                LimitField::Iterations,
                None,
                window,
                cx,
            ))
            .child(budget)
            .child(limit(
                self,
                "Active time",
                Field::Minutes,
                LimitField::Time,
                Some("min"),
                window,
                cx,
            ));
        col = col.child(self.section("Limits", limits, cx));
        if self.start().is_some() {
            col = col.child(self.render_run_in(cx));
        }
        col.child(
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Permission and question asks pause the goal until you answer."),
        )
        .into_any_element()
    }

    fn render_run_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let settings = self.services.app_settings(cx);
        let choices = model_choices(settings.as_ref(), form.harness);
        let mut col = div().flex().flex_col().gap(zpx(8.0));
        let can_use_this = matches!(
            self.start().map(|s| &s.target),
            Some(Target::Session { .. })
        );
        if can_use_this {
            let run_in = form.run_in;
            let seg =
                |id: &'static str, label: &'static str, value: RunIn, cx: &mut Context<Self>| {
                    let on = run_in == value;
                    segment(id, label, on, cx)
                        .when(on, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_form(cx, |f| f.run_in = value)
                        }))
                };
            col = col.child(div().flex().child(segmented(
                [
                    seg("goal-runin:this", "This session", RunIn::This, cx),
                    seg("goal-runin:new", "New session", RunIn::New, cx),
                ],
                cx,
            )));
        }
        if form.run_in == RunIn::This {
            let line = self.session(cx).map_or_else(
                || "This session".to_string(),
                |a| {
                    [
                        Some(stage_label(a.session.stage)),
                        Some(harness_label(a.session.harness).to_string()),
                        a.session.model.clone(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ")
                },
            );
            col = col.child(div().typed(Type::Ui).text_color(t.ink_2).child(line));
        } else {
            let harness = form.harness;
            let harnesses = HARNESSES.map(|h| {
                segment(
                    format!("goal-harness:{}", h.as_str()),
                    harness_label(h),
                    harness == h,
                    cx,
                )
                .typed(Type::Body)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let settings = this.services.app_settings(cx);
                    this.edit_form(cx, |f| {
                        f.harness = h;
                        f.model = sheet::default_model(settings.as_ref(), h);
                    })
                }))
            });
            let model = form.model.clone();
            let mut models =
                vec![
                    segment("goal-model:default", "Default model", model.is_none(), cx)
                        .typed(Type::Body)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.edit_form(cx, |f| f.model = None)),
                        ),
                ];
            for id in choices {
                let on = model.as_deref() == Some(id.as_str());
                let pick = id.clone();
                models.push(
                    segment(format!("goal-model:{id}"), id, on, cx)
                        .typed(Type::Body)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let pick = pick.clone();
                            this.edit_form(cx, |f| f.model = Some(pick))
                        })),
                );
            }
            col = col
                .child(div().flex().child(segmented(harnesses, cx)))
                .child(div().flex().flex_wrap().child(segmented(models, cx)));
            if harness != Harness::Opencode {
                let shown = form
                    .permission
                    .unwrap_or_else(|| stage_permission(self.stage(cx)));
                let modes = PERMISSIONS.map(|m| {
                    segment(
                        format!("goal-permission:{}", m.as_str()),
                        permission_label(m),
                        shown == m,
                        cx,
                    )
                    .typed(Type::Body)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_form(cx, |f| f.permission = Some(m))
                    }))
                });
                col = col.child(div().flex().flex_wrap().child(segmented(modes, cx)));
            }
        }
        self.section("Run in", col, cx)
    }

    pub(super) fn render_other_page(
        &mut self,
        phases: &[SheetPhase],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let rows: Vec<(u32, bool)> = form
            .other_rows()
            .iter()
            .map(|r| (r.id, matches!(r.check, GoalCheck::Command { .. })))
            .collect();
        let commands: Vec<(u32, bool)> = rows.iter().copied().filter(|(_, c)| *c).collect();
        let others: Vec<(u32, bool)> = rows.iter().copied().filter(|(_, c)| !*c).collect();
        let heading = if phases.is_empty() {
            "Checks"
        } else {
            "Whole plan"
        };
        let others_el = self.cards(others, None, window, cx);
        let commands_el = self.cards(commands, None, window, cx);
        let others_block = div().flex().flex_col().gap(zpx(4.0)).children(others_el);
        let add = self.add_button(None, None, cx);
        // Phased plans list the other checks first; a plan without phases lists them last.
        let (before, after) = if phases.is_empty() {
            (None, Some(others_block))
        } else {
            (Some(others_block), None)
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(heading),
            )
            .children(before)
            .child(div().flex().flex_col().gap(zpx(8.0)).children(commands_el))
            .child(div().flex().child(add))
            .children(after)
            .into_any_element()
    }

    pub(super) fn render_manual_page(&self, manual: &[ManualItem], cx: &App) -> AnyElement {
        let t = tokens(cx);
        let sections = manual.chunk_by(|a, b| a.phase == b.phase).map(|group| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .children(group[0].phase.as_ref().map(|phase| {
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(format!("Phase {phase}").to_uppercase())
                }))
                .children(group.iter().map(|item| {
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_2)
                        .child(item.title.clone())
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Manual"),
            )
            .children(sections)
            .into_any_element()
    }

    pub(super) fn nav_item(
        &self,
        item: NavItem,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let NavItem {
            id,
            label,
            icon: icon_key,
            count,
            done,
            off,
            page,
        } = item;
        let t = tokens(cx);
        track::tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .flex_none()
                .gap(zpx(8.0))
                .px(zpx(8.0))
                .typed(Type::Ui)
                .when(selected, |el| el.bg(t.accent.opacity(0.15)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = Some(page.clone());
                    cx.notify();
                }))
                .children(icon_key.map(|k| div().text_color(t.ink_dim).child(icon(k, Size::Xs))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if selected { t.ink } else { t.ink_2 })
                        .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .when(off, |el| el.opacity(0.5))
                        .child(label),
                )
                .when(off, |el| {
                    el.child(
                        div()
                            .px(zpx(4.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Tag)
                            .text_color(t.ink_dim)
                            .child("OFF"),
                    )
                })
                .when(done && !off, |el| {
                    el.child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Check, Size::Xs)),
                    )
                })
                .children(count.map(|c| {
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .when(off, |el| el.opacity(0.5))
                        .child(c)
                })),
        )
        .into_any_element()
    }

    pub(super) fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let blocked = self.blocked(cx);
        let ready = self.form.is_some();
        let busy = self.busy;
        let label = match &self.request {
            Some(GoalRequest::Edit(_)) => "Save",
            Some(GoalRequest::Extend(_)) => "Extend and resume",
            _ => "Start goal",
        };
        let cancel = button("goal-cancel", "Cancel", Variant::Subtle, cx)
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM);
        let cancel = if busy {
            cancel.opacity(0.5)
        } else {
            cancel.on_click(cx.listener(|this, _, _, cx| this.close(cx)))
        };
        let submit = button(
            "goal-submit",
            if busy { "Working…" } else { label },
            Variant::Primary,
            cx,
        )
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM);
        let submit = match (ready, blocked, busy) {
            (true, None, false) => submit.on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            (_, Some(reason), _) => submit
                .opacity(0.5)
                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
            _ => submit.opacity(0.5),
        };
        div()
            .flex_none()
            .px(zpx(20.0))
            .py(zpx(10.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_t_1()
            .border_color(t.edge)
            .when(matches!(self.request, Some(GoalRequest::Edit(_))), |el| {
                el.child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Applies after the current iteration"),
                )
            })
            .child(div().flex_1())
            .child(track::tracked("goal-cancel", cancel))
            .child(track::tracked("goal-submit", submit))
            .into_any_element()
    }
}
