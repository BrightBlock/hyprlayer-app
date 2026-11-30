//! `goalChecks.ts`: which phases a check belongs to, and the directory rules the server applies.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use hyprlayer_models::{GoalCheck, GoalEndReason};

/// The plan phases that list a check; the first one owns it.
pub fn check_phases(check: &GoalCheck) -> Vec<&str> {
    match check {
        GoalCheck::Command { phases, .. } => phases.iter().map(String::as_str).collect(),
        GoalCheck::PlanBoxes {
            phase: Some(phase), ..
        } => vec![phase.as_str()],
        _ => Vec::new(),
    }
}

pub fn home_of(check: &GoalCheck) -> Option<&str> {
    check_phases(check).first().copied()
}

/// A check runs while any phase that lists it is on; one no phase lists always runs.
pub fn phase_allows(check: &GoalCheck, off: &BTreeSet<String>) -> bool {
    let phases = check_phases(check);
    phases.is_empty() || phases.iter().any(|id| !off.contains(*id))
}

/// `parseInt`'s leading digit run, so "2a" sorts after "2" and before "10".
pub fn compare_phase_ids(a: &str, b: &str) -> Ordering {
    let lead = |s: &str| {
        let digits: String = s
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse::<u64>().ok()
    };
    match (lead(a), lead(b)) {
        (Some(na), Some(nb)) if na != nb => na.cmp(&nb),
        _ => a.cmp(b),
    }
}

/// `./app/` and `.\app\` → `app`; the worktree root is `None`, as the server's `normalize_dir`
/// reads a plan.
pub fn normalize_dir(raw: Option<&str>) -> Option<String> {
    let mut dir = raw.unwrap_or_default().trim();
    while let Some(rest) = dir.strip_prefix("./").or_else(|| dir.strip_prefix(".\\")) {
        dir = rest;
    }
    let dir = dir.trim_end_matches(['/', '\\']);
    (!dir.is_empty() && dir != ".").then(|| dir.to_string())
}

/// Relative and free of `..`; the server refuses any other directory.
pub fn dir_inside(dir: &str) -> bool {
    let bytes = dir.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let rooted = dir.starts_with(['/', '\\']);
    !drive && !rooted && dir.split(['/', '\\']).all(|part| part != "..")
}

/// What a command check is sent as: a trimmed label, a normalized directory.
pub fn final_check(check: &GoalCheck) -> GoalCheck {
    match check {
        GoalCheck::Command {
            command,
            timeout_secs,
            label,
            cwd,
            phases,
        } => GoalCheck::Command {
            command: command.clone(),
            timeout_secs: *timeout_secs,
            label: label
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string),
            cwd: normalize_dir(cwd.as_deref()),
            phases: phases.clone(),
        },
        other => other.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitField {
    Iterations,
    Budget,
    Time,
}

/// The limit an exhausted goal ran into, highlighted when extending it.
pub fn hit_limit(reason: Option<GoalEndReason>) -> Option<LimitField> {
    match reason? {
        GoalEndReason::IterationLimit => Some(LimitField::Iterations),
        GoalEndReason::BudgetLimit | GoalEndReason::TokenLimit => Some(LimitField::Budget),
        GoalEndReason::TimeLimit => Some(LimitField::Time),
        _ => None,
    }
}
