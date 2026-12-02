//! `domain/goals.ts` and `sessionGoal.ts`: a goal's labels, meters and controls, shared by the
//! goal card, the aside's Goal view and the status bar's chip.

use gpui::{App, Context, Hsla};
use hyprlayer_models::{
    Goal, GoalEndReason, GoalIteration, GoalPauseReason, GoalSpec, GoalStatus, GoalStep,
};
use hyprlayer_ui::theme::tokens;

use super::{GoalRequest, StartRequest, Target};
use crate::error::UiError;
use crate::features::session::rows::format_tokens;
use crate::navigation::{Toast, Tone};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, TabPlace};
use crate::tabs::tree::TabSpec;

/// `formatUsd`: en-US currency.
pub fn format_usd(n: f64) -> String {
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

/// `goalBudgetUnit`: the server validates exactly one cap per harness, dollars or tokens.
pub fn in_usd(goal: &Goal) -> bool {
    goal.limits.max_cost_usd.is_some()
}

/// `goalSpent`, in the goal's own budget unit.
pub fn goal_spent(goal: &Goal) -> String {
    match in_usd(goal) {
        true => format_usd(goal.spent_cost_usd),
        false => format!("{} tokens", format_tokens(goal.spent_tokens)),
    }
}

/// `iterationSpend`.
pub fn iteration_spend(goal: &Goal, iteration: &GoalIteration) -> Option<String> {
    match in_usd(goal) {
        true => iteration.cost_usd.map(format_usd),
        false => iteration
            .tokens
            .map(|t| format!("{} tokens", format_tokens(t))),
    }
}

/// `GOAL_STATUS_LABEL`.
pub fn status_label(status: GoalStatus) -> &'static str {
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
pub fn step_label(step: GoalStep) -> &'static str {
    match step {
        GoalStep::Working => "working",
        GoalStep::Checking => "checking",
        GoalStep::Waiting => "waiting on you",
        GoalStep::Resuming => "resuming",
        GoalStep::Pausing => "pausing",
        GoalStep::Stopping => "stopping",
    }
}

/// `GOAL_PAUSE_REASON_LABEL`.
pub fn pause_label(reason: GoalPauseReason) -> &'static str {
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
pub fn end_label(reason: GoalEndReason) -> &'static str {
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

/// `goalActiveSince`: the clock `active_ms` advances from, while the server's clock runs.
pub fn active_since(goal: &Goal) -> Option<f64> {
    (goal.status == GoalStatus::Running && goal.step != Some(GoalStep::Waiting))
        .then_some(goal.updated_at)
}

/// `goalActiveMs`: `active_ms` is as of `updated_at`.
pub fn active_ms(goal: &Goal, now: f64) -> f64 {
    let since = active_since(goal).map_or(0.0, |at| (now - at).max(0.0));
    (f64::from(goal.active_ms) + since).min(f64::from(goal.limits.max_active_secs) * 1000.0)
}

/// `formatActiveTime`: `h:mm:ss`, or `m:ss` under an hour.
pub fn format_active_time(ms: f64) -> String {
    let total = (ms.max(0.0) / 1000.0).floor() as u64;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    match h {
        0 => format!("{m}:{s:02}"),
        _ => format!("{h}:{m:02}:{s:02}"),
    }
}

/// `goalMeterValues`: spend and active time against their caps.
pub fn meter_values(goal: &Goal, now: f64) -> (String, String) {
    let limits = &goal.limits;
    let spend = match in_usd(goal) {
        true => format!(
            "{} / {}",
            format_usd(goal.spent_cost_usd),
            format_usd(limits.max_cost_usd.unwrap_or(0.0))
        ),
        false => format!(
            "{} / {}",
            format_tokens(goal.spent_tokens),
            format_tokens(limits.max_tokens.unwrap_or(0))
        ),
    };
    let time = format!(
        "{} / {}",
        format_active_time(active_ms(goal, now)),
        format_active_time(f64::from(limits.max_active_secs) * 1000.0)
    );
    (spend, time)
}

/// `goalMeters`: iterations, spend and time as fractions of their caps.
pub fn meters(goal: &Goal, now: f64) -> [f64; 3] {
    let fraction = |used: f64, max: f64| match max > 0.0 {
        true => (used / max).clamp(0.0, 1.0),
        false => 0.0,
    };
    let limits = &goal.limits;
    let spend = match in_usd(goal) {
        true => fraction(goal.spent_cost_usd, limits.max_cost_usd.unwrap_or(0.0)),
        false => fraction(
            f64::from(goal.spent_tokens),
            f64::from(limits.max_tokens.unwrap_or(0)),
        ),
    };
    [
        fraction(f64::from(goal.iteration), f64::from(limits.max_iterations)),
        spend,
        fraction(
            active_ms(goal, now),
            f64::from(limits.max_active_secs) * 1000.0,
        ),
    ]
}

/// The step while there is one, else the status.
fn phase(goal: &Goal) -> String {
    goal.step.map_or_else(
        || status_label(goal.status).to_lowercase(),
        |s| step_label(s).to_string(),
    )
}

/// `goalChip`.
pub fn chip_text(goal: &Goal, now: f64) -> String {
    [
        format!("{}/{}", goal.iteration, goal.limits.max_iterations),
        phase(goal),
        goal_spent(goal),
        format_active_time(active_ms(goal, now)),
    ]
    .join(" · ")
}

/// `--color-track`: `ink-dim` mixed into `panel`, 55% dark and 26.7% light.
pub fn track(cx: &App) -> Hsla {
    let t = tokens(cx);
    let share = match hyprlayer_ui::theme::mode(cx) {
        hyprlayer_ui::theme::Mode::Light => 0.267,
        _ => 0.55,
    };
    t.panel.blend(t.ink_dim.opacity(share))
}

/// `GoalControl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Pause,
    Resume,
    Stop,
    Edit,
    Extend,
    StartAgain,
}

impl Control {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Stop => "Stop",
            Self::Edit => "Edit…",
            Self::Extend => "Extend…",
            Self::StartAgain => "Start again…",
        }
    }

    /// The tail of each surface's button id: `goal-card-`, `goal-aside-`, `goal-chip-`.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
            Self::Edit => "edit",
            Self::Extend => "extend",
            Self::StartAgain => "start-again",
        }
    }

    /// Pause, resume and stop wait on the server; the rest open the sheet.
    pub fn calls(self) -> bool {
        matches!(self, Self::Pause | Self::Resume | Self::Stop)
    }

    /// `goalControls`: the server refuses update and resume on failed and stopped goals.
    pub fn of(status: GoalStatus) -> &'static [Control] {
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
pub fn spec_of(goal: &Goal) -> GoalSpec {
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

/// Where a control opens the goal sheet: the goal's workstream.
pub fn place(workstream: &str, project: &str) -> TabPlace {
    TabPlace {
        workstream: workstream.to_string(),
        project: project.to_string(),
        tab: 0,
        spec: TabSpec {
            kind: String::new(),
            key: None,
            title: String::new(),
            adopted: false,
            origin: None,
            dismissed_docs: Vec::new(),
        },
    }
}

/// `useGoalControl().run`: `done` runs once a pause, resume or stop has answered.
pub fn run<V: 'static>(
    control: Control,
    goal: &Goal,
    place: &TabPlace,
    services: &Services,
    done: impl FnOnce(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) {
    let sheet = |request: GoalRequest| Change::Open(request.tab());
    let id = goal.id.clone();
    match control {
        Control::Edit => kinds::request(place, sheet(GoalRequest::Edit(id)), cx),
        Control::Extend => kinds::request(place, sheet(GoalRequest::Extend(id)), cx),
        Control::StartAgain => {
            let start = StartRequest {
                source: goal.source,
                text: None,
                plan: None,
                phases: Vec::new(),
                manual: None,
                spec: Some(spec_of(goal)),
                target: Target::Session {
                    id: goal.session_id.clone(),
                },
                findings: Vec::new(),
                with_validation: false,
            };
            kinds::request(place, sheet(GoalRequest::Start(Box::new(start))), cx);
        }
        Control::Pause | Control::Resume | Control::Stop => services.call(
            move |c| async move {
                match control {
                    Control::Pause => c.pause_goal(id).await,
                    Control::Resume => c.resume_goal(id).await,
                    _ => c.stop_goal(id).await,
                }
            },
            move |this: &mut V, result, cx| {
                if let Err(e) = result {
                    toast(&e, cx);
                }
                done(this, cx);
            },
            cx,
        ),
    }
}

/// `useGoalControl`'s failure toast.
pub fn toast(error: &UiError, cx: &mut App) {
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
