//! `GoalChip`: the focused session's goal in the status bar, `1/5 · stopped · $0.40 · 0:02`,
//! ticking while its clock runs, over a popover with its step, meters and controls.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, Anchor, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Task, Window,
};
use hyprlayer_models::Goal;
use hyprlayer_ui::action_button::{self as widgets, Btn};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::cluster::meter_colors;
use crate::features::goals::aside::retick;
use crate::features::goals::display::{self, status_label, step_label, Control};
use crate::features::goals::session_goal::SessionGoal;
use crate::format::now_ms;

pub struct GoalChip {
    source: Entity<SessionGoal>,
    body: Entity<GoalPopover>,
    open: bool,
    /// The text the last frame drew, so the drive bridge sees the tick.
    painted: String,
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl GoalChip {
    pub fn new(source: Entity<SessionGoal>, cx: &mut Context<Self>) -> Self {
        let body = cx.new(|cx| GoalPopover::new(source.clone(), cx));
        let subscriptions = vec![
            cx.observe(&source, |this, _, cx| {
                retick(&this.source.clone(), &mut this.ticker, cx);
                cx.notify();
            }),
            cx.subscribe(&body, |this, _, _: &Close, cx| {
                this.set_open(false, cx);
            }),
        ];
        let mut this = Self {
            source,
            body,
            open: false,
            painted: String::new(),
            ticker: None,
            _subscriptions: subscriptions,
        };
        retick(&this.source.clone(), &mut this.ticker, cx);
        this
    }

    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.open != open {
            self.open = open;
            self.body.update(cx, |b, cx| b.set_open(open, cx));
            cx.notify();
        }
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.set_open(false, cx);
    }

    pub fn session(&self, cx: &App) -> String {
        self.source.read(cx).session.clone()
    }

    pub fn shows(&self, cx: &App) -> bool {
        self.source.read(cx).goal(cx).is_some()
    }

    pub fn dump(&self, cx: &App) -> Value {
        if !self.shows(cx) {
            return Value::Null;
        }
        json!({
            "text": self.painted,
            "open": self.open,
            "popover": self.open.then(|| self.body.read(cx).dump(cx)),
        })
    }
}

impl Render for GoalChip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(text) = (self.source.read(cx).goal(cx)).map(|g| display::chip_text(g, now_ms()))
        else {
            return div().into_any_element();
        };
        self.painted = text.clone();
        let trigger = tracked(
            "goal-chip",
            div()
                .id("goal-chip")
                .relative()
                .h(zpx(24.))
                .min_w_0()
                .flex_shrink(1.)
                .flex()
                .items_center()
                .gap(zpx(6.))
                .px(zpx(6.))
                .rounded(zpx(3.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .typed(Type::Meta)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .child(icon(Key::Goal, Size::Xs).text_color(t.ink_dim))
                .child(div().min_w_0().truncate().child(text)),
        );
        let (chip, body) = (cx.weak_entity(), self.body.clone());
        popover("goal-chip:menu")
            .anchor(Anchor::BottomRight)
            .open(self.open)
            .on_open_change(move |open, _, cx| {
                let _ = chip.update(cx, |this, cx| this.set_open(*open, cx));
            })
            .w(zpx(288.))
            .p(zpx(12.))
            .rounded(zpx(5.))
            .trigger_style(super::cluster::shrinking())
            .trigger(popover::trigger(trigger))
            .content(move |_, _, _| {
                tracked("goal-chip:popover", div().relative().child(body.clone()))
            })
            .into_any_element()
    }
}

/// Edit, Extend and Start again open the sheet, so the popover closes.
pub struct Close;

impl EventEmitter<Close> for GoalPopover {}

/// `GoalPopoverBody`.
pub struct GoalPopover {
    source: Entity<SessionGoal>,
    open: bool,
    pending: bool,
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl GoalPopover {
    fn new(source: Entity<SessionGoal>, cx: &mut Context<Self>) -> Self {
        let observed = cx.observe(&source, |this, _, cx| {
            this.sync_tick(cx);
            if this.open {
                cx.notify();
            }
        });
        Self {
            source,
            open: false,
            pending: false,
            ticker: None,
            _subscriptions: vec![observed],
        }
    }

    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = open;
        self.sync_tick(cx);
        if open {
            cx.notify();
        }
    }

    fn sync_tick(&mut self, cx: &mut Context<Self>) {
        if self.open {
            retick(&self.source.clone(), &mut self.ticker, cx);
        } else {
            self.ticker = None;
        }
    }

    fn controls(&self, goal: &Goal) -> Vec<Btn<Control>> {
        Control::of(goal.status)
            .iter()
            .map(|&c| {
                Btn::new(format!("goal-chip-{}", c.slug()), c.label(), c)
                    .enabled(!(self.pending && c.calls()))
            })
            .collect()
    }

    fn act(&mut self, control: &Control, _: &mut Window, cx: &mut Context<Self>) {
        let control = *control;
        let source = self.source.read(cx);
        let Some(goal) = source.goal(cx).cloned() else {
            return;
        };
        let (place, services) = (
            display::place(&source.workstream, &source.project),
            source.services.clone(),
        );
        // A sheet control leaves an in-flight pause, resume or stop pending.
        self.pending |= control.calls();
        display::run(
            control,
            &goal,
            &place,
            &services,
            |this: &mut Self, cx| {
                this.pending = false;
                cx.notify();
            },
            cx,
        );
        if !control.calls() {
            cx.emit(Close);
        }
        cx.notify();
    }

    fn step(goal: &Goal) -> String {
        goal.step.map_or("—", step_label).to_string()
    }

    fn last(goal: &Goal) -> String {
        (goal.last_reason.clone())
            .or_else(|| goal.last_outcome.map(|o| o.as_str().to_string()))
            .unwrap_or_else(|| "—".into())
    }

    /// The meter rows: label, fraction and value.
    fn meters(goal: &Goal, now: f64) -> [(&'static str, f64, String); 3] {
        let [iterations, spend, time] = display::meters(goal, now);
        let (spend_value, time_value) = display::meter_values(goal, now);
        [
            (
                "iter",
                iterations,
                format!("{} / {}", goal.iteration, goal.limits.max_iterations),
            ),
            (
                if display::in_usd(goal) { "$" } else { "tok" },
                spend,
                spend_value,
            ),
            ("time", time, time_value),
        ]
    }

    fn dump(&self, cx: &App) -> Value {
        let Some(goal) = self.source.read(cx).goal(cx) else {
            return Value::Null;
        };
        let controls = self.controls(goal);
        json!({
            "title": format!("Goal · {}", status_label(goal.status).to_lowercase()),
            "condition": goal.condition,
            "step": Self::step(goal),
            "last": Self::last(goal),
            "meters": Self::meters(goal, now_ms()).iter().map(|(label, fraction, value)| json!({
                "label": label,
                "percent": (fraction * 100.).round(),
                "value": value,
            })).collect::<Vec<_>>(),
            "buttons": controls.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
            "enabled": controls.iter().filter(|b| b.enabled).map(|b| b.id.clone()).collect::<Vec<_>>(),
        })
    }
}

/// `GoalMeterRow`: a `UsageMeter` and its value.
fn meter_row(label: &'static str, fraction: f64, value: String, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let percent = (fraction * 100.).round() as u32;
    let (fill, ink, weight) = meter_colors(percent, t);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(12.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(6.))
                .child(div().typed(Type::UiSm).text_color(t.ink_4).child(label))
                .child(
                    div()
                        .h(zpx(4.))
                        .w(zpx(34.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(t.edge)
                        .child(
                            div()
                                .h_full()
                                .w(relative(percent as f32 / 100.))
                                .rounded_full()
                                .bg(fill),
                        ),
                )
                .child(
                    div()
                        .typed(Type::UiSm)
                        .font_weight(weight)
                        .text_color(ink)
                        .child(format!("{percent}%")),
                ),
        )
        .child(div().typed(Type::Meta).text_color(t.ink_dim).child(value))
        .into_any_element()
}

impl Render for GoalPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(goal) = self.source.read(cx).goal(cx).cloned() else {
            return div().child(hyprlayer_ui::icon::spinner(Size::Sm, t.ink_dim));
        };
        let buttons: Vec<_> = (self.controls(&goal).iter())
            .map(|b| widgets::render(b, Self::act, cx))
            .collect();
        let meters: Vec<AnyElement> = Self::meters(&goal, now_ms())
            .into_iter()
            .map(|(label, fraction, value)| meter_row(label, fraction, value, cx))
            .collect();
        let term = |dt: &'static str, dd: String| {
            div()
                .flex()
                .gap(zpx(12.))
                .child(
                    div()
                        .w(zpx(40.))
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(dt),
                )
                .child(div().min_w_0().text_color(t.ink).child(dd))
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(10.))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(format!(
                        "Goal · {}",
                        status_label(goal.status).to_lowercase()
                    )),
            )
            .child(
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_2)
                    .child(goal.condition.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.))
                    .typed(Type::Ui)
                    .child(term("Step", Self::step(&goal)))
                    .child(term("Last", Self::last(&goal))),
            )
            .child(div().flex().flex_col().gap(zpx(6.)).children(meters))
            .when(!buttons.is_empty(), |el| {
                el.child(div().flex().flex_wrap().gap(zpx(8.)).children(buttons))
            })
    }
}
