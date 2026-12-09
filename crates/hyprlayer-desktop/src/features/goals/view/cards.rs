//! Check command cards, check rows and phase page rendering for `GoalView`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_models::GoalCheck;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::switch::compact as toggle;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::form::Field;
use super::GoalView;
use crate::features::goals::checks::{check_phases, home_of, normalize_dir, phase_allows};
use crate::features::goals::sheet::{
    check_kind_label, command_label, CommandField, Page, SheetPhase, COMMAND_TIMEOUT_SECS,
};

fn format_timeout(secs: u32) -> String {
    if secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

impl GoalView {
    fn command_card(
        &mut self,
        id: u32,
        phase_dir: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let Some(row_data) = form.rows.iter().find(|r| r.id == id).cloned() else {
            return div().into_any_element();
        };
        let GoalCheck::Command {
            command,
            timeout_secs,
            cwd,
            ..
        } = &row_data.check
        else {
            return div().into_any_element();
        };
        let runs = phase_allows(&row_data.check, &form.phase_off);
        let lit = runs && row_data.on;
        let label = command_label(&row_data.check);
        let dir = normalize_dir(cwd.as_deref());
        let own_dir = dir.filter(|d| Some(d.as_str()) != phase_dir);
        let editing = self.editing == Some(id);
        let toggle_el = toggle(format!("goal-check:{id}"), lit, runs, cx).when(runs, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| this.edit_form(cx, |f| f.toggle_row(id))))
        });
        let edit_id = format!("goal-edit:{id}");
        let edit = track::tracked(
            edit_id.clone(),
            div()
                .id(SharedString::from(edit_id))
                .relative()
                .size(zpx(24.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(if editing { t.ink } else { t.ink_dim })
                .when(editing, |el| el.bg(t.edge.opacity(0.6)))
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.editing = if this.editing == Some(id) {
                        None
                    } else {
                        Some(id)
                    };
                    cx.notify();
                }))
                .child(icon(Key::Edit, Size::Xs)),
        );
        let head = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(toggle_el)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .when(!lit, |el| el.opacity(0.5))
                    .child(label),
            )
            .children(own_dir.map(|d| {
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("{d}/"))
            }))
            .when(*timeout_secs != COMMAND_TIMEOUT_SECS, |el| {
                el.child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(format_timeout(*timeout_secs)),
                )
            })
            .child(edit);
        let mut card = div()
            .px(zpx(12.0))
            .py(zpx(10.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(head);
        if editing {
            let (command_text, added) = (command.clone(), row_data.added);
            let grid_row = |label: &'static str, el: AnyElement| {
                div()
                    .flex()
                    .items_start()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .w(zpx(72.0))
                            .flex_none()
                            .pt(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(el))
            };
            let placeholder = if command_text.trim().is_empty() {
                "Named after its command".to_string()
            } else {
                command_text.trim().to_string()
            };
            let label_el = self.field(
                Field::Command(id, CommandField::Label),
                &placeholder,
                window,
                cx,
            );
            let command_el = self.field(Field::Command(id, CommandField::Command), "", window, cx);
            let dir_el = self.field(
                Field::Command(id, CommandField::Dir),
                "Worktree root",
                window,
                cx,
            );
            let timeout_el = self.field(Field::Command(id, CommandField::Timeout), "", window, cx);
            let mut edit = div()
                .ml(zpx(44.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(grid_row("Label", label_el))
                .child(grid_row("Command", command_el))
                .child(grid_row(
                    "Runs in",
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(div().flex_1().min_w_0().child(dir_el))
                        .child(div().typed(Type::Ui).text_color(t.ink_dim).child("Timeout"))
                        .child(div().w(zpx(80.0)).child(timeout_el))
                        .child(div().typed(Type::Ui).text_color(t.ink_dim).child("s"))
                        .into_any_element(),
                ));
            if added {
                let remove_id = format!("goal-remove:{id}");
                edit = edit.child(div().pl(zpx(82.0)).flex().child(track::tracked(
                    remove_id.clone(),
                    button(SharedString::from(remove_id), "Remove", Variant::Danger, cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.editors
                                .retain(|f, _| !matches!(f, Field::Command(row, _) if *row == id));
                            this.editing = None;
                            this.edit_form(cx, |f| f.remove_row(id))
                        }),
                    ),
                )));
            }
            card = card.child(edit);
        } else if !command.trim().is_empty() {
            card = card.child(
                div()
                    .ml(zpx(44.0))
                    .px(zpx(10.0))
                    .py(zpx(6.0))
                    .rounded(zpx(3.0))
                    .bg(t.panel_2)
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .when(!lit, |el| el.opacity(0.5))
                    .child(command.clone()),
            );
        }
        card.into_any_element()
    }

    fn check_line(&self, id: u32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let Some(row_data) = form.rows.iter().find(|r| r.id == id) else {
            return div().into_any_element();
        };
        let evaluator_model = self
            .services
            .app_settings(cx)
            .and_then(|s| s.goals.evaluator_model);
        let detail = match &row_data.check {
            GoalCheck::PlanBoxes { phase: Some(p), .. } => {
                format!("Phase {p}'s automated boxes ticked")
            }
            GoalCheck::PlanBoxes { phase: None, .. } => {
                "Every phase's automated boxes ticked".into()
            }
            GoalCheck::Evaluator { model } => model
                .clone()
                .or(evaluator_model)
                .unwrap_or_else(|| "Default model".into()),
            GoalCheck::Validation { .. } => "A fresh validate session once the rest pass".into(),
            GoalCheck::Command { .. } => String::new(),
        };
        let on = row_data.on;
        div()
            .min_h(zpx(32.0))
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(toggle(format!("goal-check:{id}"), on, true, cx).on_click(
                cx.listener(move |this, _, _, cx| this.edit_form(cx, |f| f.toggle_row(id))),
            ))
            .child(
                div()
                    .w(zpx(96.0))
                    .flex_none()
                    .typed(Type::Ui)
                    .text_color(t.ink)
                    .child(check_kind_label(&row_data.check)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(detail),
            )
            .into_any_element()
    }

    pub(super) fn cards(
        &mut self,
        ids: Vec<(u32, bool)>,
        phase_dir: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        ids.into_iter()
            .map(|(id, command)| {
                if command {
                    self.command_card(id, phase_dir, window, cx)
                } else {
                    self.check_line(id, cx)
                }
            })
            .collect()
    }

    pub(super) fn add_button(
        &self,
        phase: Option<String>,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        track::tracked(
            "goal-add",
            button("goal-add", "Add command", Variant::Subtle, cx)
                .child(icon(Key::Add, Size::Xs))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let Some(form) = &mut this.form else {
                        return;
                    };
                    let id = form.add_command(phase.as_deref(), cwd.clone());
                    this.editing = Some(id);
                    cx.notify();
                    // Focus lands once the card's command field exists on the next frame.
                    cx.on_next_frame(window, move |this, window, cx| {
                        this.focus(&Field::Command(id, CommandField::Command), window, cx);
                    });
                })),
        )
        .into_any_element()
    }

    pub(super) fn render_phase_page(
        &mut self,
        phase: &SheetPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let pid = phase.id.clone();
        let own: Vec<(u32, bool)> = form
            .own_rows(&pid)
            .iter()
            .map(|r| (r.id, matches!(r.check, GoalCheck::Command { .. })))
            .collect();
        let shared: Vec<(u32, String, String, bool)> = form
            .rows
            .iter()
            .filter(|r| {
                matches!(r.check, GoalCheck::Command { .. })
                    && home_of(&r.check) != Some(pid.as_str())
                    && check_phases(&r.check).contains(&pid.as_str())
            })
            .map(|r| {
                (
                    r.id,
                    command_label(&r.check),
                    home_of(&r.check).unwrap_or_default().to_string(),
                    form.included(r),
                )
            })
            .collect();
        let has_commands = own.iter().any(|(_, c)| *c);
        let common = form.common_dir(&pid);
        let on = !form.phase_off.contains(&pid);
        let toggle_pid = pid.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(
                div()
                    .flex_none()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(format!("Phase {pid}")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(phase.name.clone().unwrap_or_default()),
            )
            .child(
                toggle(format!("goal-phase-on:{pid}"), on, true, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let id = toggle_pid.clone();
                        this.edit_form(cx, |f| f.toggle_phase(&id))
                    },
                )),
            )
            .child(
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Run these checks"),
            );
        let runs_in = has_commands.then(|| {
            let placeholder = if common.is_none() {
                "Each check sets its own"
            } else {
                "Worktree root"
            };
            let dir = self.field(Field::PhaseDir(pid.clone()), placeholder, window, cx);
            div()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(
                    div()
                        .flex_none()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Runs in"),
                )
                .child(div().flex_1().min_w_0().child(dir))
        });
        let phase_dir = common
            .as_deref()
            .map(|d| normalize_dir(Some(d)))
            .unwrap_or_default();
        let cards = self.cards(own, phase_dir.as_deref(), window, cx);
        let add = self.add_button(Some(pid.clone()), common.filter(|c| !c.is_empty()), cx);
        let shared_section = (!shared.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child("SHARED WITH EARLIER PHASES"),
                )
                .children(shared.into_iter().map(|(id, label, home, included)| {
                    let row_id = format!("goal-shared:{id}");
                    let target = home.clone();
                    track::tracked(
                        row_id.clone(),
                        row(SharedString::from(row_id), Tier::Compact, cx)
                            .gap(zpx(8.0))
                            .typed(Type::Ui)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = Some(Page::Phase(target.clone()));
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.ink_2)
                                    .when(!included, |el| el.opacity(0.5))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(format!("Phase {home}")),
                            ),
                    )
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(header)
            .children(runs_in)
            .child(div().flex().flex_col().gap(zpx(8.0)).children(cards))
            .child(div().flex().child(add))
            .children(shared_section)
            .into_any_element()
    }
}
