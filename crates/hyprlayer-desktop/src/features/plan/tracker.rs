//! `planTracker.ts` over the doc's boxes alone: the session's todos, subagents and current task
//! are G7's, so the only signal is the workstream's stage and whether a plan session is busy.

use hyprlayer_models::Stage;

use super::doc::{CheckGroup, PlanDoc, RowKind};

pub const STILL_WRITING: &str = "Still writing…";
pub const WAITING_FOR_PLAN: &str = "Waiting for the agent to present the plan";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Draft,
    Tracking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Done,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseState {
    Done,
    InProgress,
    Pending,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Pending => "pending",
        }
    }
}

impl PhaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::InProgress => "in_progress",
            Self::Pending => "pending",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Signal {
    pub stage: Option<Stage>,
    pub busy: bool,
}

#[derive(Clone, Debug)]
pub struct TrackedRow {
    pub key: String,
    pub title: String,
    pub state: TaskState,
    pub kind: RowKind,
}

#[derive(Clone, Debug)]
pub struct TrackedPhase {
    pub label: String,
    pub name: String,
    pub state: PhaseState,
    pub rows: Vec<TrackedRow>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub done: u32,
    pub total: u32,
}

impl Count {
    fn of<'a>(rows: impl Iterator<Item = &'a TrackedRow>) -> Self {
        rows.fold(Self::default(), |c, r| Self {
            done: c.done + u32::from(r.state == TaskState::Done),
            total: c.total + 1,
        })
    }
}

#[derive(Clone, Debug)]
pub struct OpenManual {
    pub phase: String,
    pub key: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct Tracked {
    pub mode: Mode,
    pub phases: Vec<TrackedPhase>,
    /// 1-based; `None` only for a plan without phases.
    pub current_phase: Option<usize>,
    pub done: u32,
    pub total: u32,
    pub checks: Count,
    pub automated: Count,
    pub manual: Count,
    pub open_manual: Vec<OpenManual>,
    /// Half-units over twice the units, so a half-credit row stays exact.
    pub progress: (u32, u32),
    pub all_done: bool,
}

fn phase_state(rows: &[TrackedRow]) -> PhaseState {
    if rows.is_empty() {
        PhaseState::Pending
    } else if rows.iter().all(|r| r.state == TaskState::Done) {
        PhaseState::Done
    } else if rows.iter().any(|r| r.state != TaskState::Pending) {
        PhaseState::InProgress
    } else {
        PhaseState::Pending
    }
}

pub fn track(doc: &PlanDoc, signal: Signal) -> Tracked {
    let status = doc.status.as_deref().map(str::to_lowercase);
    let mode = match status.as_deref() {
        // A presented plan not yet approved outranks the implement stage.
        Some("awaiting approval" | "changes requested") => Mode::Draft,
        Some("active" | "implemented" | "approved") => Mode::Tracking,
        _ if signal.stage == Some(Stage::Implement) => Mode::Tracking,
        _ => Mode::Draft,
    };
    let phases: Vec<TrackedPhase> = doc
        .phases
        .iter()
        .map(|p| {
            let rows: Vec<TrackedRow> = p
                .rows
                .iter()
                .map(|r| TrackedRow {
                    key: r.key.clone(),
                    title: r.title.clone(),
                    state: if r.checked {
                        TaskState::Done
                    } else {
                        TaskState::Pending
                    },
                    kind: r.kind,
                })
                .collect();
            TrackedPhase {
                label: p.label.clone(),
                name: p.name.clone(),
                state: phase_state(&rows),
                rows,
            }
        })
        .collect();

    // The first unfinished phase from the last one with progress on, so an earlier phase left open
    // (a deferred check) doesn't claim the work.
    let started = |p: &TrackedPhase| p.rows.iter().any(|r| r.state != TaskState::Pending);
    let finished = |p: &TrackedPhase| p.state == PhaseState::Done;
    let frontier = phases.iter().rposition(started).unwrap_or(0);
    let home = phases
        .iter()
        .enumerate()
        .position(|(i, p)| i >= frontier && !finished(p))
        .or_else(|| phases.iter().position(|p| !finished(p)))
        .or_else(|| phases.len().checked_sub(1));

    let all = || phases.iter().flat_map(|p| &p.rows);
    let tally = Count::of(all());
    let is_check = |r: &&TrackedRow| matches!(r.kind, RowKind::Check(_));
    let in_group = |group| move |r: &&TrackedRow| r.kind == RowKind::Check(Some(group));
    // Phases stand in for rows when no phase has any.
    let (units, units_done, half) = if tally.total > 0 {
        (tally.total, tally.done, 0)
    } else {
        let count = |state| phases.iter().filter(|p| p.state == state).count() as u32;
        (
            phases.len() as u32,
            count(PhaseState::Done),
            count(PhaseState::InProgress),
        )
    };
    let all_done = units > 0 && units_done == units;
    let current_phase = (!phases.is_empty()).then(|| match home.filter(|_| !all_done) {
        Some(at) => at + 1,
        None => phases.len(),
    });
    let open_manual = phases
        .iter()
        .flat_map(|p| {
            p.rows
                .iter()
                .filter(|r| {
                    r.kind == RowKind::Check(Some(CheckGroup::Manual)) && r.state != TaskState::Done
                })
                .map(|r| OpenManual {
                    phase: p.label.clone(),
                    key: r.key.clone(),
                    title: r.title.clone(),
                })
        })
        .collect();
    Tracked {
        mode,
        current_phase,
        done: tally.done,
        total: tally.total,
        checks: Count::of(all().filter(is_check)),
        automated: Count::of(all().filter(in_group(CheckGroup::Automated))),
        manual: Count::of(all().filter(in_group(CheckGroup::Manual))),
        open_manual,
        progress: (2 * units_done + half, 2 * units),
        all_done,
        phases,
    }
}

/// `tasksDone` over the doc alone; the session's todo and criteria signals are G7's.
pub fn tasks_done(t: &Tracked) -> bool {
    let built = |p: &TrackedPhase| {
        let mut tasks = p.rows.iter().filter(|r| r.kind == RowKind::Task).peekable();
        tasks.peek().is_some() && tasks.all(|r| r.state == TaskState::Done)
    };
    t.all_done || (!t.phases.is_empty() && t.phases.iter().all(built))
}

fn plural(n: u32, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub fn progress_label(t: &Tracked) -> String {
    let tasks = Count {
        done: t.done - t.checks.done,
        total: t.total - t.checks.total,
    };
    let ungrouped = Count {
        done: t.checks.done - t.automated.done - t.manual.done,
        total: t.checks.total - t.automated.total - t.manual.total,
    };
    [
        (tasks, plural(tasks.total, "task")),
        (t.automated, format!("{} automated", t.automated.total)),
        (t.manual, format!("{} manual", t.manual.total)),
        (ungrouped, plural(ungrouped.total, "check")),
    ]
    .into_iter()
    .filter(|(c, _)| c.total > 0)
    .map(|(c, of)| format!("{} of {of}", c.done))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// Labels can start at 0 or carry a letter (5b), so a phase's label and position can differ.
pub fn phase_line(t: &Tracked) -> Option<String> {
    let current = t.current_phase?;
    let label = t.phases.get(current - 1).map_or("", |p| p.label.as_str());
    let position = format!("{current} of {}", t.phases.len());
    Some(if !label.is_empty() && label != current.to_string() {
        format!("Phase {label} · {position}")
    } else {
        format!("Phase {position}")
    })
}

/// The draft footer's "3 phases · 0 of 4 automated · …".
pub fn phases_line(t: &Tracked) -> String {
    [plural(t.phases.len() as u32, "phase"), progress_label(t)]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `approvalFor`'s thoughts-doc branch; the presented, inline and `plan_exit` approvals are G7's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Hidden,
    Ready,
    Blocked(&'static str),
}

pub fn approval(indexed: bool, status: Option<&str>, signal: Signal) -> Approval {
    if !indexed {
        Approval::Blocked(WAITING_FOR_PLAN)
    } else if !super::doc::is_draft(status) {
        Approval::Hidden
    } else if signal.busy {
        Approval::Blocked(STILL_WRITING)
    } else {
        Approval::Ready
    }
}
