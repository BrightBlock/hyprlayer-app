//! `GoalAside`: the right aside's Goal view of the focused session's newest goal, with its
//! status, controls, meters, per-iteration timeline and the picked iteration's checks
//! (`GoalCheckResults`).

use std::collections::HashSet;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use hyprlayer_models::{
    Goal, GoalCheck, GoalCheckKind, GoalCheckOutcome, GoalCheckResult, GoalIteration, GoalSource,
    GoalStatus,
};
use hyprlayer_ui::action_button::{self as widgets, Btn};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon, spinner};
use hyprlayer_ui::rows::{self, Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::display::{self, Control, active_since, iteration_spend, status_label, step_label};
use super::session_goal::SessionGoal;
use crate::format::doc_title;
use crate::format::{self, elapsed, now_ms};

const TAIL_LINES: usize = 6;

/// `useGoalAsideIteration`: the iteration whose checks the Goal view lists; unset, or another
/// goal's, means the newest.
#[derive(Default)]
pub struct GoalPick {
    pub goal: Option<String>,
    pub n: Option<u32>,
}

impl GoalPick {
    pub fn set(&mut self, goal: &str, n: u32) {
        self.goal = Some(goal.to_string());
        self.n = Some(n);
    }

    fn of(&self, goal: &Goal) -> Option<u32> {
        self.n
            .filter(|_| self.goal.as_deref() == Some(goal.id.as_str()))
    }
}

/// A timeline row asks the transcript to jump to its iteration's divider.
pub struct Jump(pub String);

impl EventEmitter<Jump> for GoalAside {}

/// Isolated 1s clock tile so ticking Active time does not re-render `GoalAside` or clone iterations.
struct ActiveTimeTile {
    source: Entity<SessionGoal>,
    ticker: Option<Task<()>>,
    _observe: Subscription,
}

impl ActiveTimeTile {
    fn new(source: Entity<SessionGoal>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&source, |this, _, cx| {
            retick(&this.source.clone(), &mut this.ticker, cx);
            cx.notify();
        });
        let mut this = Self {
            source,
            ticker: None,
            _observe: observe,
        };
        retick(&this.source.clone(), &mut this.ticker, cx);
        this
    }
}

impl Render for ActiveTimeTile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let value = self
            .source
            .read(cx)
            .goal(cx)
            .map(|goal| display::meter_values(goal, now_ms()).1)
            .unwrap_or_default();
        div()
            .min_w_0()
            .rounded(zpx(5.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2.opacity(0.4))
            .px(zpx(10.))
            .py(zpx(8.))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("ACTIVE TIME"),
            )
            .child(
                div()
                    .mt(zpx(2.))
                    .truncate()
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(value),
            )
    }
}

pub struct GoalAside {
    source: Entity<SessionGoal>,
    pick: Entity<GoalPick>,
    active_time: Entity<ActiveTimeTile>,
    /// `useGoalControl`'s pending: a pause, resume or stop in flight.
    pending: bool,
    /// Open Output tails, Show all tails and the passed fold, keyed by goal and iteration.
    open: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug)]
enum Act {
    Control(Control),
}

/// `goalActiveSince`'s ticking: once a second while the goal's clock runs.
pub fn retick<V: 'static>(
    source: &Entity<SessionGoal>,
    ticker: &mut Option<Task<()>>,
    cx: &mut Context<V>,
) {
    let ticking = (source.read(cx).goal(cx)).is_some_and(|g| active_since(g).is_some());
    match (ticking, ticker.is_some()) {
        (true, false) => {
            *ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }))
        }
        (false, true) => *ticker = None,
        _ => {}
    }
}

/// `sourceLine`.
fn source_line(goal: &Goal) -> String {
    let title = goal
        .source_ref
        .as_deref()
        .map(doc_title)
        .unwrap_or_default();
    match goal.source {
        GoalSource::Composer => "Ad-hoc goal".into(),
        GoalSource::Plan | GoalSource::PlanPhase => [
            Some(format!("From plan {title}").trim().to_string()),
            goal.source_phase.clone(),
        ]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · "),
        GoalSource::Research => format!("From research {title}").trim().to_string(),
        GoalSource::Validation => "From validation findings".into(),
    }
}

/// `startedLine`.
fn started_line(goal: &Goal) -> String {
    let at = format::clock_time(goal.started_at, format::Hour::TwoDigit);
    match &goal.author {
        Some(author) => format!("started {at} by {}", author.device),
        None => format!("started {at}"),
    }
}

fn pill(goal: &Goal) -> String {
    [Some(status_label(goal.status)), goal.step.map(step_label)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The checked iteration the view lists: the picked one, else the newest.
fn shown<'a>(
    goal: &Goal,
    iterations: &'a [GoalIteration],
    pick: &GoalPick,
) -> Option<&'a GoalIteration> {
    let checked = || iterations.iter().filter(|it| !it.results.is_empty());
    let picked = pick.of(goal);
    checked()
        .find(|it| Some(it.n) == picked)
        .or_else(|| checked().next_back())
}

fn outcome_of(it: &GoalIteration) -> &'static str {
    match (it.outcome, it.ended_at) {
        (None, None) => "running",
        (None, Some(_)) => "paused",
        (Some(o), _) => o.as_str(),
    }
}

/// The timeline row's middle: elapsed and spend once done, else the goal's step.
fn row_text(goal: &Goal, it: &GoalIteration) -> String {
    match it.ended_at {
        Some(end) => [
            Some(elapsed(end - it.started_at)),
            iteration_spend(goal, it),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · "),
        None => format!("{}…", goal.step.map_or("working", step_label)),
    }
}

const fn kind_label(kind: GoalCheckKind) -> &'static str {
    match kind {
        GoalCheckKind::Command => "Command",
        GoalCheckKind::PlanBoxes => "Plan boxes",
        GoalCheckKind::Evaluator => "Evaluator",
        GoalCheckKind::Validation => "Validation",
    }
}

fn check_label(check: &GoalCheck) -> String {
    match check {
        GoalCheck::Command { command, label, .. } => {
            label.clone().unwrap_or_else(|| command.clone())
        }
        GoalCheck::PlanBoxes { .. } => kind_label(GoalCheckKind::PlanBoxes).into(),
        GoalCheck::Evaluator { .. } => kind_label(GoalCheckKind::Evaluator).into(),
        GoalCheck::Validation { .. } => kind_label(GoalCheckKind::Validation).into(),
    }
}

fn check_kind(check: &GoalCheck) -> GoalCheckKind {
    match check {
        GoalCheck::Command { .. } => GoalCheckKind::Command,
        GoalCheck::PlanBoxes { .. } => GoalCheckKind::PlanBoxes,
        GoalCheck::Evaluator { .. } => GoalCheckKind::Evaluator,
        GoalCheck::Validation { .. } => GoalCheckKind::Validation,
    }
}

/// `notRun`: layers run in order and stop at the first failure, so the unrun ones are the tail.
fn not_run(goal: &Goal, it: &GoalIteration) -> Vec<String> {
    let ran: Vec<GoalCheckKind> = it.results.iter().map(|r| r.kind).collect();
    let commands_run = (it.results.iter())
        .filter(|r| r.kind == GoalCheckKind::Command)
        .count();
    let commands = (goal.checks.iter())
        .filter(|c| check_kind(c) == GoalCheckKind::Command)
        .skip(commands_run);
    let layers = (goal.checks.iter())
        .filter(|c| check_kind(c) != GoalCheckKind::Command && !ran.contains(&check_kind(c)));
    commands.chain(layers).map(check_label).collect()
}

/// `byPhase`: the results grouped by plan phase, in first-seen order.
type PhaseGroup<'a> = (Option<&'a str>, Vec<(usize, &'a GoalCheckResult)>);

fn by_phase(results: &[GoalCheckResult]) -> Vec<PhaseGroup<'_>> {
    results
        .iter()
        .enumerate()
        .fold(Vec::new(), |mut groups, (i, r)| {
            let phase = r.phase.as_deref();
            match groups.iter_mut().find(|(p, _)| *p == phase) {
                Some((_, members)) => members.push((i, r)),
                None => groups.push((phase, vec![(i, r)])),
            }
            groups
        })
}

/// `validationCounts`: one finding per tail line, failing checks prefixed.
fn validation_counts(tail: &str) -> Option<String> {
    let findings: Vec<&str> = tail.lines().filter(|l| !l.trim().is_empty()).collect();
    let failing = findings
        .iter()
        .filter(|l| l.starts_with("Failed check: "))
        .count();
    let issues = findings.len() - failing;
    let plural = |n: usize, word: &str| match n {
        1 => format!("1 {word}"),
        n => format!("{n} {word}s"),
    };
    let parts: Vec<String> = [
        (issues > 0).then(|| plural(issues, "issue")),
        (failing > 0).then(|| plural(failing, "failing check")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `CheckTicks`: one tick per result, a gap between phases, so a failure reads at a glance.
pub fn check_ticks(results: &[GoalCheckResult], cx: &App) -> AnyElement {
    let t = tokens(cx);
    let track = display::track(cx);
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(zpx(2.))
        .overflow_hidden()
        .children(results.iter().enumerate().map(|(i, r)| {
            let gap = i > 0 && r.phase != results[i - 1].phase;
            div()
                .h(zpx(12.))
                .w(zpx(4.))
                .flex_none()
                .rounded(zpx(1.))
                .when(gap, |el| el.ml(zpx(4.)))
                .bg(match r.outcome {
                    GoalCheckOutcome::Pass => track,
                    GoalCheckOutcome::Fail => t.bad,
                    GoalCheckOutcome::Error => t.warn,
                })
        }))
        .into_any_element()
}

impl GoalAside {
    pub fn new(
        source: Entity<SessionGoal>,
        pick: Entity<GoalPick>,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_time = {
            let source = source.clone();
            cx.new(|cx| ActiveTimeTile::new(source, cx))
        };
        let subscriptions = vec![
            cx.observe(&source, |_, _, cx| cx.notify()),
            cx.observe(&pick, |_, _, cx| cx.notify()),
        ];
        Self {
            source,
            pick,
            active_time,
            pending: false,
            open: HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn session(&self, cx: &App) -> String {
        self.source.read(cx).session.clone()
    }

    fn controls(&self, goal: &Goal) -> Vec<Btn<Act>> {
        Control::of(goal.status)
            .iter()
            .map(|&c| {
                Btn::new(
                    format!("goal-aside-{}", c.slug()),
                    c.label(),
                    Act::Control(c),
                )
                .enabled(!(self.pending && c.calls()))
            })
            .collect()
    }

    fn act(&mut self, act: &Act, _: &mut Window, cx: &mut Context<Self>) {
        let Act::Control(control) = *act;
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
        cx.notify();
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
    }

    fn toggle(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.open.remove(&key) {
            self.open.insert(key);
        }
        cx.notify();
    }

    /// The drive bridge's `aside.goal`.
    pub fn dump(&self, cx: &App) -> Value {
        let source = self.source.read(cx);
        let Some(goal) = source.goal(cx) else {
            return Value::Null;
        };
        let iterations = source.iterations(cx);
        let shown = shown(goal, iterations, self.pick.read(cx));
        let (spend, time) = display::meter_values(goal, now_ms());
        let controls = self.controls(goal);
        json!({
            "status": goal.status.as_str(),
            "pill": pill(goal),
            "controls": controls.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
            "enabled": controls.iter().filter(|b| b.enabled).map(|b| b.id.clone()).collect::<Vec<_>>(),
            "condition": goal.condition,
            "source": format!("{} · {}", source_line(goal), started_line(goal)),
            "tiles": {
                "iterations": format!("{} / {}", goal.iteration, goal.limits.max_iterations),
                "spend": spend,
                "time": time,
            },
            "rows": iterations.iter().map(|it| json!({
                "n": it.n,
                "outcome": outcome_of(it),
                "text": row_text(goal, it),
                "reason": it.reason,
            })).collect::<Vec<_>>(),
            "shown": shown.map(|it| it.n),
            "checks": shown.map(|it| json!({
                "failed": it.results.iter().filter(|r| r.outcome != GoalCheckOutcome::Pass).map(|r| r.label.clone()).collect::<Vec<_>>(),
                "passed": it.results.iter().filter(|r| r.outcome == GoalCheckOutcome::Pass).count(),
                "notRun": not_run(goal, it),
            })),
        })
    }

    fn timeline_row(
        &self,
        goal: &Goal,
        it: &GoalIteration,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = format!("goal-timeline-row:{}", it.n);
        let mark: AnyElement = match (it.outcome, it.ended_at) {
            (None, None) => spinner(Size::Xs, t.ink_dim).into_any_element(),
            (None, Some(_)) => icon(Key::Paused, Size::Xs).into_any_element(),
            (Some(GoalCheckOutcome::Pass), _) => icon(Key::Check, Size::Xs)
                .text_color(t.ok)
                .into_any_element(),
            (Some(_), _) => icon(Key::Failed, Size::Xs)
                .text_color(t.bad_ink)
                .into_any_element(),
        };
        let mono = |w: f32, text: String| {
            div()
                .w(zpx(w))
                .flex_none()
                .font_family(fonts::mono().family)
                .text_color(t.ink_dim)
                .child(text)
        };
        let middle: Vec<AnyElement> = match it.ended_at {
            Some(end) => vec![
                mono(56., elapsed(end - it.started_at)).into_any_element(),
                mono(64., iteration_spend(goal, it).unwrap_or_default()).into_any_element(),
            ],
            None => vec![
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(row_text(goal, it))
                    .into_any_element(),
            ],
        };
        let (goal_id, n, checked) = (goal.id.clone(), it.n, !it.results.is_empty());
        let message = it.client_message_id.clone();
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .w_full()
                .gap(zpx(8.))
                .px(zpx(8.))
                .typed(Type::Ui)
                .when(selected, |el| rows::chosen(el, &t))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if checked {
                        this.pick.update(cx, |p, cx| {
                            p.set(&goal_id, n);
                            cx.notify();
                        });
                    }
                    cx.emit(Jump(message.clone()));
                }))
                .child(
                    div()
                        .w(zpx(12.))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .child(mark),
                )
                .child(
                    div()
                        .w(zpx(20.))
                        .flex_none()
                        .font_family(fonts::mono().family)
                        .text_color(t.ink)
                        .child(it.n.to_string()),
                )
                .children(middle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_dim)
                        .child(it.reason.clone().unwrap_or_default()),
                ),
        )
        .into_any_element()
    }

    fn result_row(
        &self,
        key: &str,
        i: usize,
        result: &GoalCheckResult,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let pass = result.outcome == GoalCheckOutcome::Pass;
        let validation = result.kind == GoalCheckKind::Validation;
        let detail = match (result.exit_code, result.outcome) {
            (Some(code), _) => Some(format!("exit {code}")),
            (None, GoalCheckOutcome::Error) => Some("error".into()),
            _ if validation => validation_counts(&result.output_tail),
            _ => None,
        };
        let tail = (!pass && !result.output_tail.is_empty()).then_some(result.output_tail.as_str());
        let validate = result.session_id.clone().filter(|_| validation);
        let out_key = format!("{key}:out:{i}");
        let open = tail.is_some() && self.open.contains(&out_key);
        let action = |id: String, label: &'static str| {
            div()
                .id(SharedString::from(id.clone()))
                .relative()
                .rounded(zpx(4.))
                .px(zpx(4.))
                .py(zpx(2.))
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .child(label)
        };
        let open_button = validate.map(|session| {
            let source = self.source.read(cx);
            let place = display::place(&source.workstream, &source.project);
            tracked(
                "goal-check-open-validate",
                action("goal-check-open-validate".into(), "Open").on_click(move |_, _, cx| {
                    crate::tabs::kinds::open_session(&place, &session, "Validate", cx)
                }),
            )
        });
        let output_button = tail.map(|_| {
            let id = format!("goal-check-output:{i}");
            let key = out_key.clone();
            tracked(
                id.clone(),
                action(id, if open { "Hide output" } else { "Output" })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(key.clone(), cx))),
            )
        });
        let reason = result.reason.as_ref().map(|r| {
            div()
                .mt(zpx(2.))
                .pl(zpx(20.))
                .text_color(t.ink_dim)
                .child(match result.kind {
                    GoalCheckKind::Evaluator => format!("“{r}”"),
                    _ => r.clone(),
                })
        });
        let tail_view = tail.filter(|_| open).map(|tail| {
            let all_key = format!("{key}:all:{i}");
            let all = self.open.contains(&all_key);
            let lines: Vec<&str> = tail.trim_end().lines().collect();
            let clipped = lines.len() > TAIL_LINES;
            let text = match all || !clipped {
                true => tail.trim_end().to_string(),
                false => lines[lines.len() - TAIL_LINES..].join("\n"),
            };
            div()
                .mt(zpx(4.))
                .pl(zpx(20.))
                .child(
                    div()
                        .id(SharedString::from(format!("{key}:tail:{i}")))
                        .max_h(zpx(384.))
                        .overflow_y_scroll()
                        .rounded(zpx(4.))
                        .bg(t.surface.opacity(0.6))
                        .p(zpx(8.))
                        .font_family(fonts::mono().family)
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(text),
                )
                .when(clipped, |el| {
                    let id = format!("goal-check-tail-all:{i}");
                    el.child(div().mt(zpx(4.)).flex().child(
                        action(id, if all { "Show less" } else { "Show all" }).on_click(
                            cx.listener(move |this, _, _, cx| this.toggle(all_key.clone(), cx)),
                        ),
                    ))
                })
        });
        div()
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(zpx(8.))
                    .child(
                        icon(if pass { Key::Check } else { Key::Failed }, Size::Xs)
                            .flex_none()
                            .text_color(if pass { t.ok } else { t.bad_ink }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(t.ink)
                            .child(result.label.clone()),
                    )
                    .children(detail.map(|d| {
                        div()
                            .flex_none()
                            .font_family(fonts::mono().family)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(d)
                    }))
                    .when(open_button.is_some() || output_button.is_some(), |el| {
                        el.child(
                            div()
                                .ml_auto()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(zpx(4.))
                                .children(open_button)
                                .children(output_button),
                        )
                    }),
            )
            .children(reason)
            .children(tail_view)
            .into_any_element()
    }

    /// `GoalCheckResults`: failures first, under their phase; the passes fold into one line.
    fn results(&self, goal: &Goal, it: &GoalIteration, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let key = format!("{}:{}", goal.id, it.n);
        let groups = by_phase(&it.results);
        let phased = groups.iter().any(|(p, _)| p.is_some());
        let sections: Vec<AnyElement> = groups
            .iter()
            .filter_map(|(phase, members)| {
                let failed: Vec<_> = (members.iter())
                    .filter(|(_, r)| r.outcome != GoalCheckOutcome::Pass)
                    .collect();
                (!failed.is_empty()).then(|| {
                    let header = phased.then(|| {
                        div()
                            .mb(zpx(4.))
                            .flex()
                            .items_baseline()
                            .gap(zpx(8.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(
                                        phase.map_or("Whole plan".into(), |p| format!("Phase {p}")),
                                    ),
                            )
                            .child(div().text_color(t.ink_dim).child(format!(
                                "{} of {} failed",
                                failed.len(),
                                members.len()
                            )))
                    });
                    let rows: Vec<AnyElement> = failed
                        .iter()
                        .map(|(i, r)| self.result_row(&key, *i, r, cx))
                        .collect();
                    div()
                        .children(header)
                        .child(div().flex().flex_col().gap(zpx(6.)).children(rows))
                        .into_any_element()
                })
            })
            .collect();
        let passed: Vec<(usize, &GoalCheckResult)> = (it.results.iter().enumerate())
            .filter(|(_, r)| r.outcome == GoalCheckOutcome::Pass)
            .collect();
        let fold_key = format!("{key}:passed");
        let show_passed = self.open.contains(&fold_key);
        let passed_view = (!passed.is_empty()).then(|| {
            let rows: Vec<AnyElement> = match show_passed {
                true => passed
                    .iter()
                    .map(|(i, r)| self.result_row(&key, *i, r, cx))
                    .collect(),
                false => Vec::new(),
            };
            div()
                .child(tracked(
                    "goal-check-passed",
                    div()
                        .id("goal-check-passed")
                        .relative()
                        .ml(zpx(-6.))
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .px(zpx(6.))
                        .py(zpx(4.))
                        .rounded(zpx(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle(fold_key.clone(), cx)),
                        )
                        .child(icon(Key::Check, Size::Xs).flex_none().text_color(t.ok))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(format!("{} passed", passed.len())),
                        )
                        .child(
                            div()
                                .ml_auto()
                                .flex_none()
                                .text_color(t.ink_dim)
                                .child(icon(
                                    if show_passed {
                                        Key::ChevronDown
                                    } else {
                                        Key::ChevronRight
                                    },
                                    Size::Xs,
                                )),
                        ),
                ))
                .when(!rows.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(zpx(4.))
                            .flex()
                            .flex_col()
                            .gap(zpx(6.))
                            .children(rows),
                    )
                })
        });
        let skipped = not_run(goal, it);
        let skipped_view = (!skipped.is_empty()).then(|| {
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(zpx(8.))
                .text_color(t.ink_dim)
                .child(
                    div()
                        .w(zpx(12.))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .child("–"),
                )
                .child(div().min_w_0().truncate().child(skipped.join(", ")))
                .child(div().flex_none().child("not run"))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.))
            .typed(Type::Ui)
            .children(sections)
            .children(passed_view)
            .children(skipped_view)
            .into_any_element()
    }
}

impl Render for GoalAside {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let source = self.source.read(cx);
        let Some(goal) = source.goal(cx).cloned() else {
            return div().into_any_element();
        };
        let detail = source.detail(cx).is_some();
        let iterations = source.iterations(cx).to_vec();
        let picked = shown(&goal, &iterations, self.pick.read(cx)).cloned();
        let (spend, _) = display::meter_values(&goal, now_ms());
        let running = goal.status == GoalStatus::Running;
        let buttons: Vec<_> = (self.controls(&goal).iter())
            .map(|b| widgets::render(b, Self::act, cx))
            .collect();
        let label = |text: String| {
            div()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child(text.to_uppercase())
        };
        let tile = |label_text: &'static str, value: String| {
            div()
                .min_w_0()
                .rounded(zpx(5.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2.opacity(0.4))
                .px(zpx(10.))
                .py(zpx(8.))
                .child(label(label_text.into()))
                .child(
                    div()
                        .mt(zpx(2.))
                        .truncate()
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(value),
                )
        };
        let rows: Vec<AnyElement> = match detail {
            false => vec![spinner(Size::Sm, t.ink_dim).into_any_element()],
            true => iterations
                .iter()
                .map(|it| {
                    let selected = picked.as_ref().is_some_and(|p| p.n == it.n);
                    self.timeline_row(&goal, it, selected, cx)
                })
                .collect(),
        };
        let checks = picked.as_ref().map(|it| {
            div()
                .child(
                    div()
                        .mt(zpx(16.))
                        .child(label(format!("Checks · iteration {}", it.n))),
                )
                .child(div().mt(zpx(6.)).child(self.results(&goal, it, cx)))
        });
        tracked(
            "goal-aside",
            div()
                .id("goal-aside")
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .p(zpx(12.))
                .typed(Type::Ui)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(zpx(8.))
                        .child(icon(Key::Goal, Size::Sm).text_color(t.ink_dim))
                        .child(
                            div()
                                .rounded(zpx(3.))
                                .px(zpx(6.))
                                .py(zpx(2.))
                                .font_weight(FontWeight::MEDIUM)
                                .bg(if running { t.accent_soft } else { t.panel_2 })
                                .text_color(if running { t.ink } else { t.ink_2 })
                                .child(pill(&goal)),
                        )
                        .child(
                            div()
                                .ml_auto()
                                .flex()
                                .flex_wrap()
                                .gap(zpx(6.))
                                .children(buttons),
                        ),
                )
                .child(
                    div()
                        .mt(zpx(12.))
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(goal.condition.clone()),
                )
                .child(
                    div()
                        .mt(zpx(2.))
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(format!("{} · {}", source_line(&goal), started_line(&goal))),
                )
                .child(
                    div()
                        .mt(zpx(12.))
                        .grid()
                        .grid_cols(3)
                        .gap(zpx(8.))
                        .child(tile(
                            "Iterations",
                            format!("{} / {}", goal.iteration, goal.limits.max_iterations),
                        ))
                        .child(tile("Spend", spend))
                        .child(self.active_time.clone()),
                )
                .child(div().mt(zpx(16.)).child(label("Iterations".into())))
                .child(div().mt(zpx(4.)).flex().flex_col().children(rows))
                .children(checks),
        )
        .into_any_element()
    }
}
