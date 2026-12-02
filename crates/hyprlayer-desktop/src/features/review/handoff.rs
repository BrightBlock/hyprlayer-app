//! `GoalFinishedCard`'s met variant and the `GoalHandoff` inside it: a met goal that built or
//! validated the plan offers the next step itself, until one is taken.

use std::sync::Arc;

use gpui::{
    div, App, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{
    Goal, GoalCheck, GoalCheckOutcome, GoalDetail, GoalIteration, GoalSource, GoalStatus,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::flow::{
    open_session, pr_query, sessions_query, ship_gate, start_validate, LaunchAs, PrQuery,
    SessionsQuery,
};
use super::seams;
use super::steps::ValidateStep;
use super::widgets::{self, card_shadow, Btn};
use super::Review;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::session::rows::format_tokens;
use crate::query::{fetch, Query};
use crate::tabs::kinds::TabPlace;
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
pub fn format_elapsed(ms: f64) -> String {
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

/// `GoalIterationDivider`'s label: the count against the limit, then time and spend once it ended.
pub fn iteration_label(goal: &Goal, it: &GoalIteration) -> String {
    let spend = || match goal.limits.max_cost_usd {
        Some(_) => it.cost_usd.map(format_usd),
        None => it.tokens.map(|n| format!("{} tokens", format_tokens(n))),
    };
    let ended = it
        .ended_at
        .map(|end| std::iter::once(format_elapsed(end - it.started_at)).chain(spend()));
    std::iter::once(format!(
        "Iteration {} of {}",
        it.n, goal.limits.max_iterations
    ))
    .chain(ended.into_iter().flatten())
    .collect::<Vec<_>>()
    .join(" · ")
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

#[derive(Clone, Debug)]
enum Act {
    Validate(String),
    Review,
    Ship,
}

type GoalQuery = Entity<Query<String, GoalDetail>>;

/// What the gate reads once a met goal shows the hand-off.
struct Gate {
    sessions: SessionsQuery,
    pr: PrQuery,
    _subscriptions: [Subscription; 3],
}

pub struct GoalCard {
    review: Review,
    session: String,
    place: TabPlace,
    from: LaunchAs,
    goals: Entity<Query<String, Vec<Goal>>>,
    detail: Option<(String, GoalQuery, Subscription)>,
    gate: Option<Gate>,
    validating: bool,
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

    /// Only the met variant is ported; a paused, failed or stopped goal shows no card.
    pub fn met<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goal(cx).filter(|g| g.status == GoalStatus::Met)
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
            let services = self.review.services.clone();
            let sessions = sessions_query(&services, &self.place.workstream, cx);
            let (pr, pr_changed) = pr_query(&services, &self.place.workstream, cx);
            self.gate = Some(Gate {
                _subscriptions: [
                    cx.observe(&sessions, |_, _, cx| cx.notify()),
                    cx.observe(&pr, |_, _, cx| cx.notify()),
                    pr_changed,
                ],
                sessions,
                pr,
            });
        }
        cx.notify();
    }

    /// `useIteration`: the iteration a divider's prompt started, with its goal.
    pub fn iteration<'a>(
        &self,
        client_message_id: &str,
        cx: &'a App,
    ) -> Option<(&'a Goal, &'a GoalIteration)> {
        let detail = self.detail.as_ref()?.1.read(cx).last()?;
        detail
            .iterations
            .iter()
            .find(|it| it.client_message_id == client_message_id)
            .map(|it| (&detail.goal, it))
    }

    fn iterations<'a>(&self, cx: &'a App) -> &'a [GoalIteration] {
        self.detail
            .as_ref()
            .and_then(|(_, q, _)| q.read(cx).last())
            .map_or(&[], |d| d.iterations.as_slice())
    }

    /// `N iterations · spend · active · last check`.
    fn body(&self, goal: &Goal, cx: &App) -> String {
        let iterations = if goal.iteration == 1 {
            "iteration"
        } else {
            "iterations"
        };
        [
            Some(format!("{} {iterations}", goal.iteration)),
            Some(goal_spent(goal)),
            Some(format!(
                "{} active",
                format_elapsed(f64::from(goal.active_ms))
            )),
            last_check(self.iterations(cx)),
        ]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }

    fn buttons(&self, goal: &Goal, cx: &App) -> Vec<Btn<Act>> {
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
        let can_ship = self.gate.as_ref().is_some_and(|g| {
            let view = self
                .review
                .services
                .workstreams
                .read(cx)
                .last()
                .and_then(|l| l.iter().find(|w| w.item.id == self.place.workstream));
            let sessions = g.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
            ship_gate(view, g.pr.read(cx).last(), sessions, None, cx).can_ship
        });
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
                .enabled(can_ship && seams.ship.is_some()),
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
        let Some(goal) = self.met(cx) else {
            return Value::Null;
        };
        let handoff = self.handing_off(cx).then(|| {
            let buttons = self.buttons(goal, cx);
            json!({
                "buttons": buttons.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
                "enabled": buttons.iter().filter(|b| b.enabled).map(|b| b.id.clone()).collect::<Vec<_>>(),
                "validating": self.validating,
            })
        });
        json!({
            "status": goal.status.as_str(),
            "title": "Goal met",
            "condition": goal.condition,
            "body": self.body(goal, cx),
            "before": before,
            "handoff": handoff,
        })
    }
}

impl Render for GoalCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(goal) = self.met(cx).cloned() else {
            return div();
        };
        let buttons: Vec<_> = match self.handing_off(cx) {
            true => self
                .buttons(&goal, cx)
                .iter()
                .map(|b| widgets::render(b, Self::act, cx))
                .collect(),
            false => Vec::new(),
        };
        let error = self.error.as_ref().map(|e| {
            div()
                .mt(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.bad_ink)
                .child(e.message.clone())
        });
        let card = tracked("goal-card", div().relative())
            .mt(zpx(20.0))
            .p(zpx(14.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.line_strong)
            .bg(t.panel)
            .child(
                tracked("goal-card-title", div().relative())
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(icon(Key::Goal, Size::Sm).text_color(t.ink_2))
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child("Goal met"),
                    ),
            )
            .child(
                tracked("goal-card-condition", div().relative())
                    .mt(zpx(6.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(goal.condition.clone()),
            )
            .child(
                tracked("goal-card-body", div().relative())
                    .mt(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(self.body(&goal, cx)),
            );
        let card = match buttons.is_empty() {
            true => card,
            false => card.child(
                tracked("goal-card-actions", div().relative())
                    .mt(zpx(10.0))
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.0))
                    .children(buttons),
            ),
        };
        card.children(error).shadow(card_shadow(cx))
    }
}
