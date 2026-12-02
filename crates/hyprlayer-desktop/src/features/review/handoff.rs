//! `GoalFinishedCard`: an ended goal, or one paused on the user, with the `GoalHandoff` a met goal
//! that built or validated the plan offers until a next step is taken.

use std::sync::Arc;

use gpui::{
    div, App, Context, Entity, EventEmitter, FontWeight, Hsla, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{
    Goal, GoalCheck, GoalCheckOutcome, GoalDetail, GoalEndReason, GoalIteration, GoalPauseReason,
    GoalSource, GoalSpec, GoalStatus,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::flow::{open_session, start_validate, LaunchAs};
use super::seams;
use super::steps::ValidateStep;
use super::widgets::{self, card_shadow, Btn};
use super::Review;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::goals::{GoalRequest, StartRequest, Target};
use crate::features::session::rows::format_tokens;
use crate::navigation::{Toast, Tone};
use crate::query::{fetch, Query};
use crate::tabs::kinds::{self, Change, TabPlace};
use crate::tabs::tree::TabSpec;

/// `goalOwnsNextStep`: the ready card steps aside while a met goal offers the next step.
pub fn goal_owns_next_step(goal: Option<&Goal>, step: Option<&ValidateStep>) -> bool {
    let Some(goal) = goal.filter(|g| g.status == GoalStatus::Met && step.is_none()) else {
        return false;
    };
    matches!(goal.source, GoalSource::Plan | GoalSource::PlanPhase)
        || goal
            .checks
            .iter()
            .any(|c| matches!(c, GoalCheck::Validation { .. }))
}

/// `formatUsd`: en-US currency.
fn format_usd(n: f64) -> String {
    let n = if n.is_finite() { n } else { 0.0 };
    let cents = (n.abs() * 100.0).round() as u64;
    let whole = (cents / 100).to_string();
    let grouped: Vec<String> = whole
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    let sign = if n < 0.0 && cents > 0 { "-" } else { "" };
    format!("{sign}${}.{:02}", grouped.join(","), cents % 100)
}

/// `formatElapsed`.
fn format_elapsed(ms: f64) -> String {
    let secs = ms.max(0.0) / 1000.0;
    if secs < 60.0 {
        return format!("{secs:.1}s");
    }
    let mins = (secs / 60.0).floor() as u64;
    match mins < 60 {
        true => format!("{mins}m {:02}s", (secs % 60.0).floor() as u64),
        false => format!("{}h {:02}m", mins / 60, mins % 60),
    }
}

/// `goalSpent`, in the goal's own budget unit.
fn goal_spent(goal: &Goal) -> String {
    match goal.limits.max_cost_usd {
        Some(_) => format_usd(goal.spent_cost_usd),
        None => format!("{} tokens", format_tokens(goal.spent_tokens)),
    }
}

/// `lastCheckLine`.
fn last_check(iterations: &[GoalIteration]) -> Option<String> {
    let last = iterations.iter().rev().find(|it| !it.results.is_empty())?;
    let n = last.results.len();
    Some(
        match last
            .results
            .iter()
            .find(|r| r.outcome != GoalCheckOutcome::Pass)
        {
            None => format!("last check: {n} of {n} passed"),
            Some(failed) => match (failed.exit_code, &failed.reason) {
                (Some(code), _) => format!("last: {} exited {code}", failed.label),
                (None, Some(reason)) => format!("last: {}: {reason}", failed.label),
                (None, None) => format!("last: {}", failed.label),
            },
        },
    )
}

/// The user item an ended goal's card sits above: the first sent once it ended.
pub fn anchor(goal: &Goal, items: &[TranscriptItem]) -> Option<String> {
    let ended = goal.ended_at?;
    items
        .iter()
        .find(|it| matches!(&it.kind, ItemKind::User { created_at: Some(at), .. } if *at >= ended))
        .map(|it| it.id.clone())
}

/// `GOAL_PAUSE_REASON_LABEL`.
fn pause_label(reason: GoalPauseReason) -> &'static str {
    match reason {
        GoalPauseReason::User => "paused by you",
        GoalPauseReason::NeedsHuman => "a decision is needed",
        GoalPauseReason::TurnFailures => "turns kept failing",
        GoalPauseReason::HarnessCrashes => "the agent kept crashing",
        GoalPauseReason::RestartLoop => "restarts made no progress",
        GoalPauseReason::RelaunchFailed => "the session could not relaunch",
    }
}

/// `GOAL_END_REASON_LABEL`.
fn end_label(reason: GoalEndReason) -> &'static str {
    match reason {
        GoalEndReason::ChecksPassed => "checks passed",
        GoalEndReason::IterationLimit => "iteration limit",
        GoalEndReason::BudgetLimit => "budget limit",
        GoalEndReason::TokenLimit => "token limit",
        GoalEndReason::TimeLimit => "time limit",
        GoalEndReason::Stalled => "no progress",
        GoalEndReason::ChecksBroken => "checks broken",
        GoalEndReason::StoppedByUser => "stopped by you",
        GoalEndReason::SessionEnded => "session ended",
        GoalEndReason::WorkstreamArchived => "workstream archived",
    }
}

/// `GoalControl`.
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

    fn id(self) -> &'static str {
        match self {
            Self::Pause => "goal-card-pause",
            Self::Resume => "goal-card-resume",
            Self::Stop => "goal-card-stop",
            Self::Edit => "goal-card-edit",
            Self::Extend => "goal-card-extend",
            Self::StartAgain => "goal-card-start-again",
        }
    }

    /// `goalControls`: the server refuses update and resume on failed and stopped goals.
    fn of(status: GoalStatus) -> &'static [Control] {
        match status {
            GoalStatus::Running => &[Self::Pause, Self::Stop, Self::Edit],
            GoalStatus::Paused => &[Self::Resume, Self::Stop, Self::Edit],
            GoalStatus::Exhausted => &[Self::Extend, Self::StartAgain],
            GoalStatus::Failed | GoalStatus::Stopped => &[Self::StartAgain],
            GoalStatus::Met => &[],
        }
    }
}

/// `goalSpec`.
fn spec_of(goal: &Goal) -> GoalSpec {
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

/// `FINISHED_TONE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finish {
    Neutral,
    Failed,
    Ask,
}

impl Finish {
    fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Failed => "failed",
            Self::Ask => "ask",
        }
    }
}

/// What the card says and offers for its goal.
struct Face {
    title: String,
    tone: Finish,
    icon: (Key, &'static str),
    body: Option<String>,
    buttons: Vec<Btn<Act>>,
}

#[derive(Clone, Debug)]
enum Act {
    Validate(String),
    Review,
    Ship,
    Control(Control),
    Reply,
    TakeOver,
}

/// What the session around the card does for it: the composer is the session view's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalCardEvent {
    /// Reply and resume: focus the composer, and resume `goal` once the next send has gone.
    Reply(String),
    TakeOver,
}

impl EventEmitter<GoalCardEvent> for GoalCard {}

type GoalQuery = Entity<Query<String, GoalDetail>>;

pub struct GoalCard {
    review: Review,
    session: String,
    place: TabPlace,
    from: LaunchAs,
    goals: Entity<Query<String, Vec<Goal>>>,
    detail: Option<(String, GoalQuery, Subscription)>,
    /// The Changes panel's Ship gate, watched once a met goal shows the hand-off.
    gate: Option<Subscription>,
    validating: bool,
    /// `useGoalControl`'s pending: a pause, resume or stop in flight.
    pending: bool,
    /// Take over's collapse, by goal, status and pause reason, so a new state shows again.
    collapsed_for: Option<String>,
    error: Option<UiError>,
    _subscriptions: Vec<Subscription>,
}

impl GoalCard {
    pub fn new(review: Review, row: &ActiveSession, cx: &mut Context<Self>) -> Self {
        let ws = row.workstream.id.clone();
        let goals = review.services.query(
            ws.clone(),
            &[Topic::Goals],
            fetch(
                |c: Arc<RpcClient>, ws: String| async move { c.list_goals(Some(ws), false).await },
            ),
            cx,
        );
        let subscriptions = vec![
            cx.observe(&goals, |this, _, cx| this.follow(cx)),
            cx.observe(&review.steps, |_, _, cx| cx.notify()),
        ];
        let place = TabPlace {
            workstream: ws,
            project: row.workstream.project_path.clone(),
            tab: 0,
            spec: TabSpec {
                kind: String::new(),
                key: None,
                title: String::new(),
                adopted: false,
                origin: None,
                dismissed_docs: Vec::new(),
            },
        };
        Self {
            review,
            session: row.session.id.clone(),
            place,
            from: LaunchAs::of(&row.session),
            goals,
            detail: None,
            gate: None,
            validating: false,
            pending: false,
            collapsed_for: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    /// `useSessionGoalRow`: the session's newest goal, live or ended.
    fn goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goals
            .read(cx)
            .last()?
            .iter()
            .find(|g| g.session_id == self.session)
    }

    /// `GoalFinishedCard`: once the newest goal has ended, or paused for anything but the user.
    pub fn shown<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goal(cx).filter(|g| {
            let ended = !matches!(g.status, GoalStatus::Running | GoalStatus::Paused);
            (ended || needs_you(g)) && self.collapsed_for.as_deref() != Some(&*collapse_key(g))
        })
    }

    fn met<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.shown(cx).filter(|g| g.status == GoalStatus::Met)
    }

    /// Once a validate step exists, the validate card carries the rest of the flow.
    fn handing_off(&self, cx: &App) -> bool {
        self.met(cx).is_some() && self.review.steps.read(cx).step(&self.session).is_none()
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let id = self.goal(cx).map(|g| g.id.clone());
        if self.detail.as_ref().map(|(d, _, _)| d) != id.as_ref() {
            self.detail = id.map(|id| {
                let query = self.review.services.query(
                    id.clone(),
                    &[Topic::Goals],
                    fetch(|c: Arc<RpcClient>, id: String| async move { c.get_goal(id).await }),
                    cx,
                );
                let observed = cx.observe(&query, |_, _, cx| cx.notify());
                (id, query, observed)
            });
        }
        if self.gate.is_none() && self.met(cx).is_some() {
            self.gate = Some(crate::features::changes::observe_ship(cx));
        }
        cx.notify();
    }

    fn iterations<'a>(&self, cx: &'a App) -> &'a [GoalIteration] {
        self.detail
            .as_ref()
            .and_then(|(_, q, _)| q.read(cx).last())
            .map_or(&[], |d| d.iterations.as_slice())
    }

    fn joined(parts: impl IntoIterator<Item = Option<String>>) -> String {
        parts
            .into_iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The card's title, tone, icon, body and buttons, as `GoalFinishedCard` picks them.
    fn face(&self, goal: &Goal, cx: &App) -> Face {
        let last = last_check(self.iterations(cx));
        let controls = || {
            Control::of(goal.status)
                .iter()
                .map(|&c| Btn::new(c.id(), c.label(), Act::Control(c)))
        };
        match goal.status {
            GoalStatus::Stopped => Face {
                title: "Goal stopped".into(),
                tone: Finish::Neutral,
                icon: (Key::Goal, "goal"),
                body: None,
                buttons: controls().collect(),
            },
            GoalStatus::Met => {
                let iterations = match goal.iteration {
                    1 => "iteration",
                    _ => "iterations",
                };
                Face {
                    title: "Goal met".into(),
                    tone: Finish::Neutral,
                    icon: (Key::Goal, "goal"),
                    body: Some(Self::joined([
                        Some(format!("{} {iterations}", goal.iteration)),
                        Some(goal_spent(goal)),
                        Some(format!(
                            "{} active",
                            format_elapsed(f64::from(goal.active_ms))
                        )),
                        last,
                    ])),
                    buttons: Vec::new(),
                }
            }
            _ if needs_you(goal) => Face {
                title: "Goal paused, needs you".into(),
                tone: Finish::Ask,
                icon: (Key::Warning, "warning"),
                body: goal
                    .last_reason
                    .clone()
                    .or_else(|| goal.pause_reason.map(|r| pause_label(r).to_string())),
                buttons: vec![
                    Btn::new("goal-card-reply", "Reply and resume", Act::Reply),
                    Btn::new(
                        Control::Resume.id(),
                        Control::Resume.label(),
                        Act::Control(Control::Resume),
                    )
                    .enabled(!self.pending),
                    Btn::new(
                        Control::Stop.id(),
                        Control::Stop.label(),
                        Act::Control(Control::Stop),
                    )
                    .enabled(!self.pending),
                ],
            },
            status => {
                let failed = status == GoalStatus::Failed;
                let (title, tone, icon) = match failed {
                    true => (
                        format!(
                            "Goal failed: {}",
                            goal.end_reason.map_or("unknown", end_label)
                        ),
                        Finish::Failed,
                        (Key::Failed, "failed"),
                    ),
                    false => (
                        "Goal stopped at its limit".to_string(),
                        Finish::Neutral,
                        (Key::Paused, "paused"),
                    ),
                };
                Face {
                    title,
                    tone,
                    icon,
                    body: Some(Self::joined([
                        Some(format!(
                            "{} of {} iterations",
                            goal.iteration, goal.limits.max_iterations
                        )),
                        Some(goal_spent(goal)),
                        last,
                    ])),
                    buttons: controls()
                        .chain([Btn::new("goal-card-take-over", "Take over", Act::TakeOver)])
                        .collect(),
                }
            }
        }
    }

    fn handoff_buttons(&self, goal: &Goal, cx: &App) -> Vec<Btn<Act>> {
        let seams = seams::get(cx);
        // A goal that carried a Validation check already validated the plan.
        let validated = goal
            .checks
            .iter()
            .any(|c| matches!(c, GoalCheck::Validation { .. }));
        let plan = matches!(goal.source, GoalSource::Plan | GoalSource::PlanPhase)
            .then_some(goal.source_ref.as_ref())
            .flatten()
            .filter(|_| !validated);
        let gate = crate::features::changes::ship_for(&self.place.workstream, cx).map(|(_, g)| g);
        let can_ship = gate.as_ref().is_some_and(|g| g.ready);
        let shipping = gate.as_ref().is_some_and(|g| g.shipping);
        plan.map(|path| {
            Btn::new(
                "goal-handoff-validate",
                "Validate plan",
                Act::Validate(path.clone()),
            )
            .enabled(!self.validating)
            .busy(self.validating)
        })
        .into_iter()
        .chain([
            Btn::new("goal-handoff-review", "Review changes", Act::Review)
                .enabled(seams.open_review.is_some()),
            Btn::new("goal-handoff-ship", "Ship", Act::Ship)
                .icon(Key::Ship)
                .enabled(can_ship && seams.ship.is_some())
                .busy(shipping),
        ])
        .collect()
    }

    fn act(&mut self, act: &Act, window: &mut Window, cx: &mut Context<Self>) {
        let seams = seams::get(cx);
        match act {
            Act::Validate(path) => self.validate(path.clone(), cx),
            Act::Review => {
                if let Some(open) = seams.open_review {
                    open(&self.place, None, cx);
                }
            }
            Act::Ship => {
                if let Some(ship) = seams.ship {
                    ship(&self.place, window, cx);
                }
            }
            Act::Control(control) => self.control(*control, cx),
            Act::Reply => {
                if let Some(goal) = self.shown(cx).map(|g| g.id.clone()) {
                    cx.emit(GoalCardEvent::Reply(goal));
                }
            }
            Act::TakeOver => {
                self.collapsed_for = self.shown(cx).map(collapse_key);
                cx.emit(GoalCardEvent::TakeOver);
                cx.notify();
            }
        }
    }

    /// `useGoalControl().run`: the sheet opens for the ones that need a spec.
    fn control(&mut self, control: Control, cx: &mut Context<Self>) {
        let Some(goal) = self.shown(cx).cloned() else {
            return;
        };
        let sheet = |request: GoalRequest| Change::Open(request.tab());
        let id = goal.id.clone();
        match control {
            Control::Edit => kinds::request(&self.place, sheet(GoalRequest::Edit(id)), cx),
            Control::Extend => kinds::request(&self.place, sheet(GoalRequest::Extend(id)), cx),
            Control::StartAgain => {
                let start = StartRequest {
                    source: goal.source,
                    text: None,
                    plan: None,
                    phases: Vec::new(),
                    manual: None,
                    spec: Some(spec_of(&goal)),
                    target: Target::Session {
                        id: goal.session_id.clone(),
                    },
                    findings: Vec::new(),
                    with_validation: false,
                };
                kinds::request(&self.place, sheet(GoalRequest::Start(Box::new(start))), cx);
            }
            Control::Pause | Control::Resume | Control::Stop => {
                self.pending = true;
                cx.notify();
                self.review.services.clone().call(
                    move |c| async move {
                        match control {
                            Control::Pause => c.pause_goal(id).await,
                            Control::Resume => c.resume_goal(id).await,
                            _ => c.stop_goal(id).await,
                        }
                    },
                    |this: &mut Self, result, cx| {
                        this.pending = false;
                        if let Err(e) = result {
                            toast(&e, cx);
                        }
                        cx.notify();
                    },
                    cx,
                );
            }
        }
    }

    fn validate(&mut self, path: String, cx: &mut Context<Self>) {
        if self.validating {
            return;
        }
        self.validating = true;
        self.error = None;
        cx.notify();
        let (ws, from, parent) = (
            self.place.workstream.clone(),
            self.from.clone(),
            self.session.clone(),
        );
        self.review.services.clone().call(
            move |c| start_validate(c, ws, path, from, parent),
            |this: &mut Self, result, cx| {
                this.validating = false;
                match result {
                    // Links the validate tab to this session, as the validate card's own start does.
                    Ok(validate) => {
                        let step = ValidateStep::Agent {
                            session_id: validate.clone(),
                            accepted: false,
                        };
                        let session = this.session.clone();
                        this.review
                            .steps
                            .update(cx, |s, cx| s.set_step(&session, step, cx));
                        open_session(&this.place, &validate, "Validate", cx);
                    }
                    Err(e) => {
                        this.error = Some(UiError {
                            message: format!("Validation didn't start: {}", e.message),
                            ..e
                        })
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    /// The transcript dump's `goalCard`; `before` is the user item it sits above.
    pub fn dump(&self, before: Option<&str>, cx: &App) -> Value {
        let Some(goal) = self.shown(cx) else {
            return Value::Null;
        };
        let face = self.face(goal, cx);
        let ids = |keep: fn(&Btn<Act>) -> bool| {
            face.buttons
                .iter()
                .filter(|b| keep(b))
                .map(|b| b.id.clone())
                .collect::<Vec<_>>()
        };
        let handoff = self.handing_off(cx).then(|| {
            let buttons = self.handoff_buttons(goal, cx);
            json!({
                "buttons": buttons.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
                "enabled": buttons.iter().filter(|b| b.enabled).map(|b| b.id.clone()).collect::<Vec<_>>(),
                "busy": buttons.iter().filter(|b| b.busy).map(|b| b.id.clone()).collect::<Vec<_>>(),
                "validating": self.validating,
            })
        });
        json!({
            "status": goal.status.as_str(),
            "title": face.title,
            "tone": face.tone.as_str(),
            "icon": face.icon.1,
            "condition": (goal.status == GoalStatus::Met).then_some(&goal.condition),
            "body": face.body,
            "buttons": ids(|_| true),
            "enabled": ids(|b| b.enabled),
            "before": before,
            "handoff": handoff,
        })
    }
}

fn needs_you(goal: &Goal) -> bool {
    goal.status == GoalStatus::Paused
        && goal
            .pause_reason
            .is_some_and(|r| r != GoalPauseReason::User)
}

fn collapse_key(goal: &Goal) -> String {
    format!(
        "{}:{}:{}",
        goal.id,
        goal.status.as_str(),
        goal.pause_reason.map_or("", GoalPauseReason::as_str)
    )
}

/// `useGoalControl`'s failure toast.
fn toast(error: &UiError, cx: &mut App) {
    if let Some(nav) = cx
        .try_global::<crate::navigation::Services>()
        .map(|s| s.nav.clone())
    {
        let _ = nav.update(cx, |n, cx| {
            n.show_toast(
                Toast::new("Goal", Tone::Bad).body(error.message.clone()),
                cx,
            )
        });
    }
}

impl Render for GoalCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(goal) = self.shown(cx).cloned() else {
            return div();
        };
        let face = self.face(&goal, cx);
        let buttons: Vec<_> = face
            .buttons
            .iter()
            .map(|b| widgets::render(b, Self::act, cx))
            .collect();
        if goal.status == GoalStatus::Stopped {
            return tracked("goal-card", div().relative())
                .mt(zpx(12.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(icon(face.icon.0, Size::Xs))
                .child(tracked("goal-card-title", div().relative()).child(face.title))
                // Tauri's ghost Button inherits the line's dim ink.
                .children(buttons.into_iter().map(|b| b.text_color(t.ink_dim)));
        }
        let handoff: Vec<_> = match self.handing_off(cx) {
            true => self
                .handoff_buttons(&goal, cx)
                .iter()
                .map(|b| widgets::render(b, Self::act, cx))
                .collect(),
            false => Vec::new(),
        };
        let (border, bg, ink): (Hsla, Hsla, Hsla) = match face.tone {
            Finish::Neutral => (t.line_strong, t.panel, t.ink_2),
            Finish::Failed => (t.tints.fail_card_border, t.tints.fail_card_bg, t.bad_ink),
            Finish::Ask => (t.tints.q_card_border, t.tints.q_card_bg, t.tints.q_label),
        };
        let row = |id: &str, children: Vec<gpui::Stateful<gpui::Div>>| {
            (!children.is_empty()).then(|| {
                tracked(id, div().relative())
                    .mt(zpx(10.0))
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.0))
                    .children(children)
            })
        };
        let error = self.error.as_ref().map(|e| {
            div()
                .mt(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.bad_ink)
                .child(e.message.clone())
        });
        tracked("goal-card", div().relative())
            .mt(zpx(20.0))
            .p(zpx(14.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .child(
                tracked("goal-card-title", div().relative())
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(icon(face.icon.0, Size::Sm).text_color(ink))
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(face.title),
                    ),
            )
            .children((goal.status == GoalStatus::Met).then(|| {
                tracked("goal-card-condition", div().relative())
                    .mt(zpx(6.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(goal.condition.clone())
            }))
            .children(face.body.map(|body| {
                tracked("goal-card-body", div().relative())
                    .mt(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(body)
            }))
            .children(row("goal-card-buttons", buttons))
            .children(row("goal-card-actions", handoff))
            .children(error)
            .shadow(card_shadow(cx))
    }
}
