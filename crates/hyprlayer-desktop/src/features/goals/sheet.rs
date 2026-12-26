//! The goal sheet's form as data: `GoalSheet.tsx`'s state, its pages, and the one function that
//! says why a submit is blocked.

use std::collections::BTreeSet;

use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{GoalCheck, GoalLimits, GoalSpec, Harness, PermissionMode, Stage};

use super::Launch;
use super::checks::{
    check_phases, compare_phase_ids, dir_inside, final_check, home_of, phase_allows,
};
use crate::plan_doc::PlanDoc;

pub const GATE_RULE: &str = "A goal needs at least one command, evaluator or validation check.";
pub const OUTSIDE_RULE: &str = "A check's directory must be inside the worktree.";
pub const COMMAND_TIMEOUT_SECS: u32 = 600;
const GOAL_STAGES: [Stage; 3] = [Stage::General, Stage::Research, Stage::Implement];
const MAX_ITERATIONS: f64 = 200.0;
const MIN_ACTIVE_SECS: f64 = 60.0;
const MAX_ACTIVE_SECS: f64 = 172_800.0;
// The server's own defaults (core's settings.rs) for a profile that omits them.
const DEFAULT_COST_USD: f64 = 10.0;
const DEFAULT_TOKENS: u32 = 2_000_000;

/// The server validates exactly one cap per harness: dollars, or tokens on Codex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Usd,
    Tokens,
}

impl Unit {
    pub fn of_harness(harness: Harness) -> Self {
        if matches!(harness, Harness::Codex | Harness::Antigravity) {
            Self::Tokens
        } else {
            Self::Usd
        }
    }

    pub fn of_limits(limits: &GoalLimits) -> Self {
        if limits.max_cost_usd.is_some() {
            Self::Usd
        } else {
            Self::Tokens
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunIn {
    This,
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Goal,
    Phase(String),
    /// "Whole plan", or "Checks" when no check names a phase.
    Other,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandField {
    Label,
    Command,
    Dir,
    Timeout,
}

#[derive(Clone, Debug)]
pub struct CheckRow {
    pub id: u32,
    pub check: GoalCheck,
    pub on: bool,
    pub added: bool,
}

#[derive(Clone, Debug)]
pub struct SheetPhase {
    pub id: String,
    pub name: Option<String>,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualItem {
    pub phase: Option<String>,
    pub title: String,
}

/// Every field is the text the user sees; numbers are read only to validate and submit.
#[derive(Clone, Debug)]
pub struct GoalForm {
    pub condition: String,
    pub work_prompt: String,
    pub rows: Vec<CheckRow>,
    pub phase_off: BTreeSet<String>,
    pub iterations: String,
    pub cost_usd: String,
    pub tokens: String,
    pub active_minutes: String,
    pub run_in: RunIn,
    pub harness: Harness,
    /// `None` is "Default model", which the server resolves.
    pub model: Option<String>,
    pub permission: Option<PermissionMode>,
}

/// `Number()`: blank is 0, anything unreadable or infinite is NaN.
fn number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(f64::NAN)
}

fn integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

fn round2(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

pub fn default_model(settings: Option<&AppSettings>, harness: Harness) -> Option<String> {
    let providers = &settings?.providers;
    match harness {
        Harness::Claude => providers.claude.default_model.clone(),
        Harness::Codex => providers
            .codex
            .default_model
            .clone()
            .or_else(|| providers.codex.selected_models.first().cloned()),
        Harness::Antigravity => providers
            .antigravity
            .default_model
            .clone()
            .or_else(|| providers.antigravity.selected_models.first().cloned()),
        Harness::Opencode => providers
            .opencode
            .default_model
            .clone()
            .or_else(|| providers.opencode.selected_models.first().cloned()),
    }
    .filter(|m| !m.is_empty())
}

/// The provider's configured models, the default first; not the webview's model catalog.
pub fn model_choices(settings: Option<&AppSettings>, harness: Harness) -> Vec<String> {
    let Some(providers) = settings.map(|s| &s.providers) else {
        return Vec::new();
    };
    let configured: Vec<String> = match harness {
        Harness::Claude => providers.claude.visible_models.clone().unwrap_or_default(),
        Harness::Codex => providers.codex.selected_models.clone(),
        Harness::Antigravity => providers.antigravity.selected_models.clone(),
        Harness::Opencode => providers
            .opencode
            .selected_models
            .iter()
            .cloned()
            .chain(
                providers
                    .ollama
                    .selected_models
                    .iter()
                    .map(|id| format!("ollama/{id}")),
            )
            .collect(),
    };
    (default_model(settings, harness).into_iter())
        .chain(configured)
        .filter(|id| !id.is_empty())
        .fold(Vec::new(), |mut choices, id| {
            if !choices.contains(&id) {
                choices.push(id);
            }
            choices
        })
}

impl GoalForm {
    /// `validation` is the plan path a "until validated" request adds the Validation check for.
    pub fn new(
        spec: &GoalSpec,
        run_in: RunIn,
        validation: Option<&str>,
        settings: Option<&AppSettings>,
        antigravity_supported: bool,
    ) -> Self {
        let has = |kind: fn(&GoalCheck) -> bool| spec.checks.iter().any(kind);
        let evaluator = (!has(|c| matches!(c, GoalCheck::Evaluator { .. })))
            .then_some((GoalCheck::Evaluator { model: None }, false));
        let validated = has(|c| matches!(c, GoalCheck::Validation { .. }));
        let validation = validation.filter(|_| !validated).map(|plan_path| {
            let check = GoalCheck::Validation {
                plan_path: plan_path.to_string(),
            };
            (check, true)
        });
        let rows: Vec<CheckRow> = (spec.checks.iter().map(|c| (c.clone(), true)))
            .chain(evaluator)
            .chain(validation)
            .enumerate()
            .map(|(id, (check, on))| CheckRow {
                id: id as u32,
                check,
                on,
                added: false,
            })
            .collect();
        let launch = Launch::from_settings(settings);
        let harness = match launch.harness {
            Harness::Antigravity if !antigravity_supported => Harness::Claude,
            harness => harness,
        };
        let goals = settings.map(|s| &s.goals);
        Self {
            condition: spec.condition.clone(),
            work_prompt: spec.work_prompt.clone(),
            rows,
            phase_off: BTreeSet::new(),
            iterations: spec.limits.max_iterations.to_string(),
            cost_usd: spec
                .limits
                .max_cost_usd
                .or(goals.map(|g| g.max_cost_usd))
                .unwrap_or(DEFAULT_COST_USD)
                .to_string(),
            tokens: spec
                .limits
                .max_tokens
                .or(goals.map(|g| g.max_tokens))
                .unwrap_or(DEFAULT_TOKENS)
                .to_string(),
            active_minutes: round2(f64::from(spec.limits.max_active_secs) / 60.0).to_string(),
            run_in,
            harness,
            model: default_model(settings, harness),
            permission: launch.permission,
        }
    }

    /// No evaluator binary check: the desktop does not read the bootstrap's binaries.
    pub fn included(&self, row: &CheckRow) -> bool {
        let blank =
            matches!(&row.check, GoalCheck::Command { command, .. } if command.trim().is_empty());
        row.on && !blank && phase_allows(&row.check, &self.phase_off)
    }

    pub fn checks(&self) -> Vec<GoalCheck> {
        self.rows
            .iter()
            .filter(|r| self.included(r))
            .map(|r| final_check(&r.check))
            .collect()
    }

    fn active_secs(&self) -> f64 {
        (number(&self.active_minutes) * 60.0).round()
    }

    pub fn blocked(&self, unit: Unit, stage: Stage, new_session: bool) -> Option<&'static str> {
        let checks = self.checks();
        let gates = checks.iter().any(|c| {
            matches!(
                c,
                GoalCheck::Command { .. }
                    | GoalCheck::Evaluator { .. }
                    | GoalCheck::Validation { .. }
            )
        });
        let commands = || {
            checks.iter().filter_map(|c| match c {
                GoalCheck::Command {
                    timeout_secs, cwd, ..
                } => Some((*timeout_secs, cwd.as_deref())),
                _ => None,
            })
        };
        let iterations = number(&self.iterations);
        let cost = number(&self.cost_usd);
        let tokens = number(&self.tokens);
        let active = self.active_secs();
        if !gates {
            Some(GATE_RULE)
        } else if self.condition.trim().is_empty() {
            Some("A goal needs a condition.")
        } else if self.work_prompt.trim().is_empty() {
            Some("A goal needs a work prompt.")
        } else if commands().any(|(timeout, _)| timeout < 1) {
            Some("A command check needs a timeout of a second or more.")
        } else if commands().any(|(_, cwd)| cwd.is_some_and(|d| !dir_inside(d))) {
            Some(OUTSIDE_RULE)
        } else if !(integer(iterations) && (1.0..=MAX_ITERATIONS).contains(&iterations)) {
            Some("Iterations must be between 1 and 200.")
        } else if unit == Unit::Usd && (cost.is_nan() || cost <= 0.0) {
            Some("The budget must be more than $0.")
        } else if unit == Unit::Tokens
            && !(integer(tokens) && tokens > 0.0 && tokens <= f64::from(u32::MAX))
        {
            Some("The token cap must be more than 0.")
        } else if !(MIN_ACTIVE_SECS..=MAX_ACTIVE_SECS).contains(&active) {
            Some("Active time must be between 1 minute and 48 hours.")
        } else if new_session && !GOAL_STAGES.contains(&stage) {
            Some("Goals run in General, Research or Implement sessions.")
        } else {
            None
        }
    }

    /// Read only once `blocked` is `None`, so every number is in range.
    pub fn limits(&self, unit: Unit) -> GoalLimits {
        GoalLimits {
            max_iterations: number(&self.iterations) as u32,
            max_cost_usd: (unit == Unit::Usd).then(|| number(&self.cost_usd)),
            max_tokens: (unit == Unit::Tokens).then(|| number(&self.tokens) as u32),
            max_active_secs: self.active_secs() as u32,
        }
    }

    pub fn spec(&self, base: &GoalSpec, unit: Unit) -> GoalSpec {
        GoalSpec {
            condition: self.condition.trim().to_string(),
            work_prompt: self.work_prompt.trim().to_string(),
            checks: self.checks(),
            limits: self.limits(unit),
            ..base.clone()
        }
    }

    pub fn toggle_row(&mut self, id: u32) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
            row.on = !row.on;
        }
    }

    pub fn toggle_phase(&mut self, id: &str) {
        if !self.phase_off.remove(id) {
            self.phase_off.insert(id.to_string());
        }
    }

    pub fn own_rows(&self, phase: &str) -> Vec<&CheckRow> {
        self.rows
            .iter()
            .filter(|r| home_of(&r.check) == Some(phase))
            .collect()
    }

    pub fn other_rows(&self) -> Vec<&CheckRow> {
        self.rows
            .iter()
            .filter(|r| home_of(&r.check).is_none())
            .collect()
    }

    /// The directory every command the phase owns shares, as typed; `None` when they differ.
    pub fn common_dir(&self, phase: &str) -> Option<String> {
        let dirs: BTreeSet<&str> = self
            .own_rows(phase)
            .into_iter()
            .filter_map(|r| match &r.check {
                GoalCheck::Command { cwd, .. } => Some(cwd.as_deref().unwrap_or("")),
                _ => None,
            })
            .collect();
        (dirs.len() == 1).then(|| dirs.into_iter().next().unwrap_or("").to_string())
    }

    pub fn set_phase_dir(&mut self, phase: &str, dir: &str) {
        for row in &mut self.rows {
            if home_of(&row.check) != Some(phase) {
                continue;
            }
            if let GoalCheck::Command { cwd, .. } = &mut row.check {
                *cwd = Some(dir.to_string());
            }
        }
    }

    pub fn add_command(&mut self, phase: Option<&str>, cwd: Option<String>) -> u32 {
        let id = self.rows.iter().map(|r| r.id + 1).max().unwrap_or(0);
        self.rows.push(CheckRow {
            id,
            check: GoalCheck::Command {
                command: String::new(),
                timeout_secs: COMMAND_TIMEOUT_SECS,
                label: None,
                cwd,
                phases: phase.map(str::to_string).into_iter().collect(),
            },
            on: true,
            added: true,
        });
        id
    }

    pub fn remove_row(&mut self, id: u32) {
        self.rows.retain(|r| r.id != id);
    }

    pub fn set_command(&mut self, id: u32, field: CommandField, value: &str) {
        let Some(GoalCheck::Command {
            command,
            timeout_secs,
            label,
            cwd,
            ..
        }) = self
            .rows
            .iter_mut()
            .find(|r| r.id == id)
            .map(|r| &mut r.check)
        else {
            return;
        };
        match field {
            CommandField::Label => *label = Some(value.to_string()),
            CommandField::Command => *command = value.to_string(),
            CommandField::Dir => *cwd = Some(value.to_string()),
            // `Math.floor(Number(…))`; anything below a second blocks the submit.
            CommandField::Timeout => {
                let secs = number(value).floor();
                *timeout_secs = if secs >= 1.0 && secs <= f64::from(u32::MAX) {
                    secs as u32
                } else {
                    0
                };
            }
        }
    }
}

pub fn command_label(check: &GoalCheck) -> String {
    match check {
        GoalCheck::Command { label, command, .. } => label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .or_else(|| Some(command.trim()).filter(|c| !c.is_empty()))
            .unwrap_or("New command")
            .to_string(),
        _ => String::new(),
    }
}

pub fn check_kind_label(check: &GoalCheck) -> &'static str {
    match check {
        GoalCheck::Command { .. } => "Command",
        GoalCheck::PlanBoxes { .. } => "Plan boxes",
        GoalCheck::Evaluator { .. } => "Evaluator",
        GoalCheck::Validation { .. } => "Validation",
    }
}

fn phase_done(phase: &crate::plan_doc::Phase) -> bool {
    let mut boxes = phase.rows.iter().filter(|r| !r.is_manual()).peekable();
    boxes.peek().is_some() && boxes.all(|r| r.checked)
}

/// The phases the checks name, in the plan's order when it has loaded.
pub fn sheet_phases(rows: &[CheckRow], plan: Option<&PlanDoc>) -> Vec<SheetPhase> {
    let named: BTreeSet<&str> = rows.iter().flat_map(|r| check_phases(&r.check)).collect();
    let known: Vec<SheetPhase> = plan
        .map(|p| p.phases.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|p| named.contains(p.label.as_str()))
        .map(|p| SheetPhase {
            id: p.label.clone(),
            name: Some(p.name.replace('`', "")).filter(|n| !n.is_empty()),
            done: phase_done(p),
        })
        .collect();
    let mut rest: Vec<&str> = named
        .into_iter()
        .filter(|id| !known.iter().any(|p| p.id == *id))
        .collect();
    rest.sort_by(|a, b| compare_phase_ids(a, b));
    known
        .into_iter()
        .chain(rest.into_iter().map(|id| SheetPhase {
            id: id.to_string(),
            name: None,
            done: false,
        }))
        .collect()
}

pub fn manual_items(
    manual: Option<&[String]>,
    plan: Option<&PlanDoc>,
    phases: &[SheetPhase],
) -> Vec<ManualItem> {
    if let Some(manual) = manual {
        return manual
            .iter()
            .map(|title| ManualItem {
                phase: None,
                title: title.clone(),
            })
            .collect();
    }
    plan.map(|p| p.phases.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|p| phases.iter().any(|s| s.id == p.label))
        .flat_map(|p| {
            p.rows.iter().filter(|r| r.is_manual()).map(|r| ManualItem {
                phase: Some(p.label.clone()),
                title: r.title.clone(),
            })
        })
        .collect()
}

/// A start opens on the next unfinished phase; an edit or extend on the goal.
pub fn default_page(start: bool, phases: &[SheetPhase]) -> Page {
    if !start {
        return Page::Goal;
    }
    phases
        .iter()
        .find(|p| !p.done)
        .or(phases.first())
        .map_or(Page::Goal, |p| Page::Phase(p.id.clone()))
}

/// A page that no longer exists falls back to the goal.
pub fn resolve_page(wanted: Page, phases: &[SheetPhase], manual: &[ManualItem]) -> Page {
    match &wanted {
        Page::Phase(id) if !phases.iter().any(|p| &p.id == id) => Page::Goal,
        Page::Manual if manual.is_empty() => Page::Goal,
        _ => wanted,
    }
}

/// "3/4" while some of a group's checks are off.
pub fn on_count(form: &GoalForm, rows: &[&CheckRow]) -> String {
    let on = rows.iter().filter(|r| form.included(r)).count();
    if on == rows.len() {
        on.to_string()
    } else {
        format!("{on}/{}", rows.len())
    }
}
