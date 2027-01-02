use std::ops::Sub;
use std::time::Duration;

use hyprlayer_models::goal::{Goal, GoalCheckOutcome, GoalEndReason, GoalPauseReason};

use crate::agent::Harness;

const CHECK_ERROR_LIMIT: u32 = 3;
const STALL_LIMIT: u32 = 3;
const TURN_FAILURE_LIMIT: u32 = 2;
const NEEDS_HUMAN_PREFIX: &str = "NEEDS-HUMAN:";

/// What the runner knows at a boundary; the counters already include the iteration just closed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoundaryInput<'a> {
    pub outcome: GoalCheckOutcome,
    pub iteration: u32,
    pub max_iterations: u32,
    pub harness: Harness,
    pub spend_reached: bool,
    /// Claude's `--max-budget-usd` refused the turn; the cap is sticky, so no later turn would work.
    pub budget_tripped: bool,
    pub check_errors: u32,
    pub stall_count: u32,
    pub turn_failures: u32,
    pub last_text: Option<&'a str>,
    pub pause_requested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Boundary {
    Met,
    End(GoalEndReason),
    Pause(GoalPauseReason, Option<String>),
    Next,
}

/// First match wins: met, then limits, then failures, then pauses.
pub(crate) fn decide_boundary(input: &BoundaryInput<'_>) -> Boundary {
    if input.outcome == GoalCheckOutcome::Pass {
        return Boundary::Met;
    }
    if input.iteration >= input.max_iterations {
        return Boundary::End(GoalEndReason::IterationLimit);
    }
    if input.spend_reached || input.budget_tripped {
        return Boundary::End(spend_limit(input.harness));
    }
    if input.check_errors >= CHECK_ERROR_LIMIT {
        return Boundary::End(GoalEndReason::ChecksBroken);
    }
    if input.stall_count >= STALL_LIMIT {
        return Boundary::End(GoalEndReason::Stalled);
    }
    if input.turn_failures >= TURN_FAILURE_LIMIT {
        return Boundary::Pause(GoalPauseReason::TurnFailures, None);
    }
    if let Some(question) = input.last_text.and_then(needs_human) {
        return Boundary::Pause(GoalPauseReason::NeedsHuman, Some(question));
    }
    if input.pause_requested {
        return Boundary::Pause(GoalPauseReason::User, None);
    }
    Boundary::Next
}

/// A reading below the baseline is a new process or thread and counts whole; no reading changes nothing.
pub(crate) fn usage_delta<T>(baseline: T, value: Option<T>) -> (T, T)
where
    T: Copy + Default + PartialOrd + Sub<Output = T>,
{
    match value {
        None => (T::default(), baseline),
        Some(value) if value < baseline => (value, value),
        Some(value) => (value - baseline, value),
    }
}

pub(crate) fn uses_token_budget(harness: Harness) -> bool {
    harness.budget_unit() == hyprlayer_models::BudgetUnit::Tokens
}

/// Spend has reached its cap, in the unit the harness reports: dollars, or Codex's uncached input plus output tokens.
pub(crate) fn spend_reached(goal: &Goal, harness: Harness) -> bool {
    let limits = &goal.limits;
    if uses_token_budget(harness) {
        limits
            .max_tokens
            .is_some_and(|max| goal.spent_tokens >= max)
    } else {
        limits
            .max_cost_usd
            .is_some_and(|max| goal.spent_cost_usd >= max)
    }
}

/// The end reason for spend at its cap, in the unit the harness reports.
pub(crate) fn spend_limit(harness: Harness) -> GoalEndReason {
    if uses_token_budget(harness) {
        GoalEndReason::TokenLimit
    } else {
        GoalEndReason::BudgetLimit
    }
}

/// Codex's mid-turn cap: the goal's spend before this iteration plus the thread's growth since its send.
pub(crate) fn token_cap_reached(spent: u32, baseline: u32, thread_tokens: u32, max: u32) -> bool {
    let (delta, _) = usage_delta(baseline, Some(thread_tokens));
    spent.saturating_add(delta) >= max
}

/// What two iterations must share for the second to count as no progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StallKey<'a> {
    pub progress_hash: Option<&'a str>,
    pub outcome: GoalCheckOutcome,
    pub reason: Option<&'a str>,
}

/// Counts the current iteration; an unreadable progress hash never repeats, so it cannot stall a goal.
pub(crate) fn stall_count_after(
    prev: Option<&StallKey<'_>>,
    key: &StallKey<'_>,
    prev_count: u32,
) -> u32 {
    match prev {
        Some(prev) if key.progress_hash.is_some() && prev == key => prev_count.saturating_add(1),
        _ => 1,
    }
}

/// The question after a `NEEDS-HUMAN:` prefix on any line of the agent's last text.
pub(crate) fn needs_human(last_text: &str) -> Option<String> {
    last_text
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(NEEDS_HUMAN_PREFIX))
        .map(|question| question.trim().to_string())
}

/// The active-time timer, re-armed from the recorded `active_ms` at every (re)start.
pub(crate) fn remaining_active(max_active_secs: u32, active_ms: u32) -> Duration {
    let cap_ms = u64::from(max_active_secs) * 1000;
    Duration::from_millis(cap_ms.saturating_sub(u64::from(active_ms)))
}
