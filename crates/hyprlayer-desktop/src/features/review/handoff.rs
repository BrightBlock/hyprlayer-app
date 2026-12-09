//! `GoalFinishedCard`: an ended goal, or one paused on the user, with the `GoalHandoff` a met goal
//! that built or validated the plan offers until a next step is taken.

use std::rc::Rc;

use gpui::{
    div, AnyView, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, Hsla,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
};
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{
    Goal, GoalCheck, GoalCheckOutcome, GoalIteration, GoalPauseReason, GoalSource, GoalStatus,
    Stage,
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
use super::widgets::{self, Btn};
use super::Review;
use crate::features::goals::display::{self, end_label, goal_spent, pause_label, Control};
use crate::features::goals::session_goal::SessionGoal;
pub use crate::features::session::cards::GoalCardEvent;
use crate::features::session::cards::GoalCardSlot;
use crate::features::terminal::{launch_in_cli, ActionAgent};
use crate::navigation::toast::{self, Toast, Tone};
use crate::tabs::kinds::TabPlace;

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

impl EventEmitter<GoalCardEvent> for GoalCard {}

pub struct GoalCard {
    review: Review,
    session: String,
    place: TabPlace,
    from: LaunchAs,
    source: Entity<SessionGoal>,
    /// The Changes panel's Ship gate, watched once a met goal shows the hand-off.
    gate: Option<Subscription>,
    validating: bool,
    /// `useGoalControl`'s pending: a pause, resume or stop in flight.
    pending: bool,
    /// Take over's collapse, by goal, status and pause reason, so a new state shows again.
    collapsed_for: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl GoalCard {
    pub fn new(review: Review, row: &ActiveSession, cx: &mut Context<Self>) -> Self {
        let (ws, project) = (&row.workstream.id, &row.workstream.project_path);
        let source = cx.new(|cx| {
            SessionGoal::new(
                review.services.clone(),
                ws.clone(),
                project.clone(),
                row.session.id.clone(),
                cx,
            )
        });
        let subscriptions = vec![
            cx.observe(&source, |this, _, cx| this.follow(cx)),
            cx.observe(&review.steps, |_, _, cx| cx.notify()),
        ];
        Self {
            place: display::place(ws, project),
            review,
            session: row.session.id.clone(),
            from: LaunchAs::of(&row.session),
            source,
            gate: None,
            validating: false,
            pending: false,
            collapsed_for: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn source(&self) -> &Entity<SessionGoal> {
        &self.source
    }

    /// `useSessionGoalRow`: the session's newest goal, live or ended.
    pub fn goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.source.read(cx).goal(cx)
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

    pub fn running(&self, cx: &App) -> bool {
        self.goal(cx)
            .is_some_and(|g| g.status == GoalStatus::Running)
    }

    /// Once a validate step exists, the validate card carries the rest of the flow.
    fn handing_off(&self, cx: &App) -> bool {
        self.met(cx).is_some() && self.review.steps.read(cx).step(&self.session).is_none()
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.gate.is_none() && self.met(cx).is_some() {
            self.gate = Some(crate::features::changes::observe_ship(cx));
        }
        cx.notify();
    }

    pub fn iterations<'a>(&self, cx: &'a App) -> &'a [GoalIteration] {
        self.source.read(cx).iterations(cx)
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
                .map(|&c| Btn::new(card_id(c), c.label(), Act::Control(c)))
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
                            crate::format::elapsed(f64::from(goal.active_ms))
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
                        card_id(Control::Resume),
                        Control::Resume.label(),
                        Act::Control(Control::Resume),
                    )
                    .enabled(!self.pending),
                    Btn::new(
                        card_id(Control::Stop),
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
        // A sheet control leaves an in-flight pause, resume or stop pending.
        self.pending |= control.calls();
        cx.notify();
        let services = self.review.services.clone();
        display::run(
            control,
            &goal,
            &self.place,
            &services,
            |this: &mut Self, cx| {
                this.pending = false;
                cx.notify();
            },
            cx,
        );
    }

    fn validate(&mut self, path: String, cx: &mut Context<Self>) {
        if self.validating {
            return;
        }
        self.validating = true;
        cx.notify();
        let action = ActionAgent::new(Stage::Validate, "Validate").docs(vec![path.clone()]);
        if let Some(launched) = launch_in_cli(&self.place.workstream, action, cx) {
            cx.spawn(async move |this, cx| {
                launched.wait().await;
                let _ = this.update(cx, |this, cx| {
                    this.validating = false;
                    cx.notify();
                });
            })
            .detach();
            return;
        }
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
                    Err(e) => toast::show(
                        Toast::new("Validation didn't start", Tone::Bad).body(e.message),
                        cx,
                    ),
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

fn card_id(control: Control) -> String {
    format!("goal-card-{}", control.slug())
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
            .shadow(hyprlayer_ui::elevation::card(cx))
    }
}

impl GoalCardSlot for Entity<GoalCard> {
    fn source(&self, cx: &App) -> Entity<SessionGoal> {
        self.read(cx).source().clone()
    }

    fn shown(&self, cx: &App) -> bool {
        self.read(cx).shown(cx).is_some()
    }

    fn anchor(&self, items: &[TranscriptItem], cx: &App) -> Option<String> {
        let goal = self.read(cx).shown(cx)?;
        anchor(goal, items)
    }

    fn dump(&self, before: Option<&str>, cx: &App) -> Value {
        self.read(cx).dump(before, cx)
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn observe(&self, on_change: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription {
        cx.observe(self, move |_, cx| on_change(cx))
    }
}
