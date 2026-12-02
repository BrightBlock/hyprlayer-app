//! `GoalChip` and `GoalPopoverBody`: the focused session's goal after the model and effort, and
//! a popover with its meters and controls.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, Context, Div, Entity, FontWeight, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::{Goal, GoalSpec, GoalStatus, GoalStep};
use hyprlayer_ui::button::{button, sm, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::cluster::{bar_button, usage_meter, Menu};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::goals::{goal_spent, GoalRequest, StartRequest, Target};
use crate::features::session::rows::format_tokens;
use crate::format::{format_usd, now_ms};
use crate::navigation::Navigation;
use crate::query::{fetch, Query};

pub type GoalsQuery = Entity<Query<String, Vec<Goal>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Pause,
    Resume,
    Stop,
    Edit,
    Extend,
    StartAgain,
}

impl Control {
    fn key(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
            Self::Edit => "edit",
            Self::Extend => "extend",
            Self::StartAgain => "startAgain",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Stop => "Stop",
            Self::Edit => "Edit…",
            Self::Extend => "Extend…",
            Self::StartAgain => "Start again…",
        }
    }

    fn rpc(self) -> bool {
        matches!(self, Self::Pause | Self::Resume | Self::Stop)
    }
}

/// `goalControls`: the server refuses update and resume on failed and stopped goals.
fn controls(status: GoalStatus) -> &'static [Control] {
    match status {
        GoalStatus::Running => &[Control::Pause, Control::Stop, Control::Edit],
        GoalStatus::Paused => &[Control::Resume, Control::Stop, Control::Edit],
        GoalStatus::Exhausted => &[Control::Extend, Control::StartAgain],
        GoalStatus::Failed | GoalStatus::Stopped => &[Control::StartAgain],
        GoalStatus::Met => &[],
    }
}

/// `GOAL_STATUS_LABEL`.
fn status_label(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Running => "Running",
        GoalStatus::Paused => "Paused",
        GoalStatus::Met => "Met",
        GoalStatus::Exhausted => "Stopped at limit",
        GoalStatus::Failed => "Failed",
        GoalStatus::Stopped => "Stopped",
    }
}

/// `GOAL_STEP_LABEL`.
fn step_label(step: GoalStep) -> &'static str {
    match step {
        GoalStep::Working => "working",
        GoalStep::Checking => "checking",
        GoalStep::Waiting => "waiting on you",
        GoalStep::Resuming => "resuming",
        GoalStep::Pausing => "pausing",
        GoalStep::Stopping => "stopping",
    }
}

/// `goalActiveSince`: the clock the server's active time runs from, or `None` while it is stopped.
pub fn active_since(goal: &Goal) -> Option<f64> {
    (goal.status == GoalStatus::Running && goal.step != Some(GoalStep::Waiting))
        .then_some(goal.updated_at)
}

/// `goalActiveMs`, capped at the limit.
fn active_ms(goal: &Goal, now: f64) -> f64 {
    let ticking = active_since(goal).map_or(0., |since| (now - since).max(0.));
    (f64::from(goal.active_ms) + ticking).min(f64::from(goal.limits.max_active_secs) * 1000.)
}

/// `formatActiveTime`.
fn format_active_time(ms: f64) -> String {
    let total = (ms.max(0.) / 1000.).floor() as u64;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    match h {
        0 => format!("{m}:{s:02}"),
        _ => format!("{h}:{m:02}:{s:02}"),
    }
}

fn phase(goal: &Goal) -> String {
    goal.step.map_or_else(
        || status_label(goal.status).to_lowercase(),
        |s| step_label(s).to_string(),
    )
}

/// `chipText`: the snapshot's active time ticks uncapped, as Tauri's chip does.
fn chip_text(goal: &Goal, now: f64) -> String {
    let ticking = active_since(goal).map_or(0., |since| (now - since).max(0.));
    [
        format!("{}/{}", goal.iteration, goal.limits.max_iterations),
        phase(goal),
        goal_spent(goal),
        format_active_time(f64::from(goal.active_ms) + ticking),
    ]
    .join(" · ")
}

fn fraction(used: f64, max: Option<f64>) -> f32 {
    max.filter(|m| *m > 0.)
        .map_or(0., |m| (used / m).clamp(0., 1.)) as f32
}

/// `goalMeters` and `goalMeterValues`: (label, fraction, value) for iterations, spend and time.
fn meters(goal: &Goal, now: f64) -> [(&'static str, f32, String); 3] {
    let limits = &goal.limits;
    let spend = match limits.max_cost_usd {
        Some(max) => (
            "$",
            fraction(goal.spent_cost_usd, Some(max)),
            format!("{} / {}", format_usd(goal.spent_cost_usd), format_usd(max)),
        ),
        None => (
            "tok",
            fraction(
                f64::from(goal.spent_tokens),
                limits.max_tokens.map(f64::from),
            ),
            format!(
                "{} / {}",
                format_tokens(goal.spent_tokens),
                format_tokens(limits.max_tokens.unwrap_or(0))
            ),
        ),
    };
    let max_ms = f64::from(limits.max_active_secs) * 1000.;
    let active = active_ms(goal, now);
    [
        (
            "iter",
            fraction(
                f64::from(goal.iteration),
                Some(f64::from(limits.max_iterations)),
            ),
            format!("{} / {}", goal.iteration, limits.max_iterations),
        ),
        spend,
        (
            "time",
            fraction(active, Some(max_ms)),
            format!(
                "{} / {}",
                format_active_time(active),
                format_active_time(max_ms)
            ),
        ),
    ]
}

/// `useTickingNow`'s schedule: a young clock re-reads every 10s, an hour-old one every 5 minutes.
fn tick_delay(age_ms: f64) -> Duration {
    Duration::from_secs(match age_ms {
        a if a < 60_000. => 10,
        a if a < 3_600_000. => 30,
        _ => 300,
    })
}

fn goal_spec(goal: &Goal) -> GoalSpec {
    GoalSpec {
        condition: goal.condition.clone(),
        work_prompt: goal.work_prompt.clone(),
        source: goal.source,
        source_ref: goal.source_ref.clone(),
        source_phase: goal.source_phase.clone(),
        checks: goal.checks.clone(),
        limits: goal.limits.clone(),
    }
}

fn row(label: &'static str, value: String, t: Tokens) -> Div {
    div()
        .flex()
        .gap(zpx(12.))
        .child(
            div()
                .w(zpx(40.))
                .flex_none()
                .text_color(t.ink_dim)
                .child(label),
        )
        .child(div().min_w_0().text_color(t.ink).child(value))
}

impl Navigation {
    /// `useSessionGoalRow`: the session's newest goal, live or ended, from its workstream's list.
    pub(super) fn session_goal(
        &mut self,
        workstream: &str,
        session: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<Goal> {
        if self.controls.goals.as_ref().map(|(ws, _)| ws.as_str()) != Some(workstream) {
            let read = fetch(|c: Arc<RpcClient>, ws: String| async move {
                c.list_goals(Some(ws), false).await
            });
            let query = self
                .services
                .query(workstream.to_string(), &[Topic::Goals], read, cx);
            cx.observe(&query, |_, _, cx| cx.notify()).detach();
            self.controls.goals = Some((workstream.to_string(), query));
        }
        let session = session?;
        let (_, query) = self.controls.goals.as_ref()?;
        let goal = query
            .read(cx)
            .last()?
            .iter()
            .find(|g| g.session_id == session)
            .cloned();
        self.follow_clock(goal.as_ref().and_then(active_since), cx);
        goal
    }

    /// Re-renders the chip on `useTickingNow`'s schedule while the goal's clock runs, and never otherwise.
    fn follow_clock(&mut self, since: Option<f64>, cx: &mut Context<Self>) {
        if self.controls.tick.as_ref().map(|(at, _)| *at) == since {
            return;
        }
        self.controls.tick = since.map(|since| {
            let task = cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(tick_delay(now_ms() - since))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            });
            (since, task)
        });
    }

    pub(super) fn goal_dump(goal: &Goal) -> Value {
        json!({
            "text": chip_text(goal, now_ms()),
            "status": goal.status.as_str(),
            "step": goal.step.map(|s| s.as_str()),
        })
    }

    pub(super) fn goal_chip(&self, goal: Goal, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let text = chip_text(&goal, now_ms());
        let trigger = tracked(
            "status:goal",
            bar_button("status:goal", true, t.panel_2)
                .min_w_0()
                .flex_shrink_1()
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Goal, Size::Xs)),
                )
                .child(div().min_w_0().truncate().child(text)),
        );
        let nav = cx.weak_entity();
        let pending = self.controls.goal_pending;
        self.menu(Menu::Goal, "status:goal", trigger, None, cx)
            .trigger_style(super::cluster::shrinks())
            .content(move |_, _, cx| {
                let t = tokens(cx);
                let now = now_ms();
                let meters = meters(&goal, now).map(|(label, fraction, value)| {
                    let percent = (fraction * 100.).round() as u32;
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(zpx(12.))
                        .child(usage_meter(label, percent, t))
                        .child(div().typed(Type::Meta).text_color(t.ink_dim).child(value))
                });
                let buttons = controls(goal.status).iter().map(|&control| {
                    let (nav, goal) = (nav.clone(), goal.clone());
                    let disabled = pending && control.rpc();
                    let id = format!("status:goal:{}", control.key());
                    tracked(
                        id.clone(),
                        sm(button(
                            SharedString::from(id),
                            control.label(),
                            Variant::Ghost,
                            cx,
                        ))
                        .when(disabled, |b| b.opacity(0.5).cursor_not_allowed())
                        .when(!disabled, |b| {
                            b.on_click(move |_, window, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.goal_control(&goal, control, window, cx)
                                });
                            })
                        }),
                    )
                });
                let last = (goal.last_reason.clone())
                    .or_else(|| goal.last_outcome.map(|o| o.as_str().to_string()))
                    .unwrap_or_else(|| "—".into());
                tracked(
                    "status:goal:popover",
                    popover::panel(cx)
                        .relative()
                        .w(zpx(288.))
                        .p(zpx(12.))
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
                                .child(row(
                                    "Step",
                                    goal.step.map_or("—".into(), |s| step_label(s).to_string()),
                                    t,
                                ))
                                .child(row("Last", last, t)),
                        )
                        .child(div().flex().flex_col().gap(zpx(6.)).children(meters))
                        .when(!controls(goal.status).is_empty(), |el| {
                            el.child(div().flex().flex_wrap().gap(zpx(8.)).children(buttons))
                        }),
                )
            })
            .into_any_element()
    }

    /// `useGoalControl`: pause, resume and stop go to the server; the rest open the goal sheet.
    fn goal_control(
        &mut self,
        goal: &Goal,
        control: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = goal.id.clone();
        let sheet = match control {
            Control::Pause | Control::Resume | Control::Stop => {
                self.controls.goal_pending = true;
                cx.notify();
                return self.rpc(
                    move |c| async move {
                        match control {
                            Control::Pause => c.pause_goal(id).await,
                            Control::Resume => c.resume_goal(id).await,
                            _ => c.stop_goal(id).await,
                        }
                        .map(drop)
                    },
                    Self::goal_controlled,
                    window,
                    cx,
                );
            }
            Control::Edit => GoalRequest::Edit(id),
            Control::Extend => GoalRequest::Extend(id),
            Control::StartAgain => GoalRequest::Start(Box::new(StartRequest {
                source: goal.source,
                text: None,
                plan: None,
                phases: Vec::new(),
                manual: None,
                spec: Some(goal_spec(goal)),
                target: Target::Session {
                    id: goal.session_id.clone(),
                },
                findings: Vec::new(),
                with_validation: false,
            })),
        };
        self.controls.close();
        let Some(project) = self
            .workstream(&goal.workstream_id, cx)
            .map(|w| w.item.project_path)
        else {
            return;
        };
        self.tabs(&goal.workstream_id).open(sheet.tab());
        self.go(
            crate::navigation::Route::workstream(&project, &goal.workstream_id),
            cx,
        );
        self.save();
        cx.notify();
    }

    fn goal_controlled(
        &mut self,
        result: Result<(), UiError>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.controls.goal_pending = false;
        if let Err(e) = result {
            self.fail(&e, cx);
        }
        cx.notify();
    }
}
